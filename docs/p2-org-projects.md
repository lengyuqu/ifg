# Organization projects and planning

`ifg projects` manages cross-repository projects. Omit `--org` to use your
personal projects. `ifg project` is the repository board command.

## Create and share a project

The examples assume you own or administer the organization `acme`, and
`alice` is a current member. Use a personal or organization project name,
an explicit `name:NAME` or an explicit `id:ID`. For a numeric name, use
`name:42`. The same name can exist in your personal namespace and in
multiple organizations.

```sh
ifg projects create 42 --org acme --description "Team planning"
ifg projects role set name:42 alice editor --org acme
ifg projects role list name:42 --org acme
ifg projects item add name:42 acme/app --type issue --number 1 --org acme
ifg projects item list name:42 --org acme --archived false --all --jsonl
ifg projects role remove name:42 alice --org acme --no-input --yes
```

| Current authorization | View project and visible items | Add, edit, archive or remove items | Change settings, field definitions, iterations and grants |
| --- | --- | --- | --- |
| Organization owner or direct organization admin | Yes | Yes | Yes |
| Member with manager role | Yes | Yes | Yes |
| Member with editor role | Yes | Yes | No |
| Member with viewer role | Yes | No | No |
| Member with no grant or nonmember | No | No | No |

Only an organization owner or direct admin can create a project for it.
The owner's and direct admins' manager role is inherited and can't be removed
from an individual project. Current organization membership is required.
Leaving or being removed clears the existing membership's grants. Rejoining
requires a new grant. The organization's own last-owner protection keeps a
manager available. Deleting an organization also deletes its projects, roles,
drafts and planning data. The supported organization settings API edits the
display name. Project ownership follows the organization ID even if its slug
changes or an old slug is reused.

Every source item requires current source repository read access and a live
Issue or PR. Project roles grant project operations only. Converting a draft
also requires target repository write access. Agent roles are capped by the
current project role of the Agent owner and at most editor. The source
repository's own Agent owner check applies independently.

Repository-limited PATs see only source objects in their current allow-list.
They can change eligible source items if the PAT has write scope and the actor
has an editor or manager role. Role changes, organization project settings,
planning definitions, copying, and draft writes require a PAT without a
repository allow-list. Drafts have no source repository and are hidden from
repository-limited PATs. Organization project names and definitions may be
visible to project members with a repository-limited PAT.

Project managers can set a Markdown README and make an organization project
readable by its current members. Use an unrestricted credential for these
settings. Organization visibility adds viewer access and evaluates source
repository access for every item. An implicit viewer can see the README
and authorized linked items. Reading unlinked drafts requires an assigned
or inherited role. Repository-limited PATs continue to require an assigned
or inherited role.

```sh
ifg projects edit id:42 --org acme --readme '## Release notes' --visibility organization
ifg projects view id:42 --org acme --json --fields id,readme,visibility
ifg projects edit id:42 --org acme --clear-readme --visibility private
```

Personal projects always use `private` visibility. Project copies start
private with a fresh README, and restores retain the previous settings.
README and visibility edits require the server's `project_presentation`
capability.

## Plan work

For `projects list` and `projects item list`, plain `--json` returns a page
with a `data` array. In the examples below `--jq` receives that array directly.
Use `.[0].id` with the built-in flag, or `.data[0].id` when piping a plain
JSON page to an external jq process. With `--all`, both receive an array.
If the list changes during export and pages disagree, retry the export.

```sh
ifg projects field create name:42 priority --type single_select \
  --option normal --option urgent --org acme
ifg projects field create name:42 ship_date --type date --org acme
ifg projects field create name:42 context --type text --org acme
iteration=$(ifg projects iteration create name:42 "January planning" \
  --start 2027-01-04 --end 2027-01-15 --org acme --json --jq .id)
item=$(ifg projects item list name:42 --org acme --limit 1 --json --jq '.[0].id')
ifg projects item plan name:42 "$item" --org acme --iteration "$iteration" \
  --field priority=urgent --field ship_date=2027-01-15 --field 'context=Needs review'
ifg projects item view name:42 "$item" --org acme --json --fields id,field_values,iteration_id
ifg projects item plan name:42 "$item" --org acme --clear-field context --clear-iteration
ifg projects item list id:42 --org acme --field-id priority \
  --query 'assignee:@me is:issue is:open label:"needs review"'
```

- Dates are calendar dates in `YYYY-MM-DD` format. Iteration endpoints are
  inclusive. The UTC calendar date determines whether an iteration has ended.
  A past iteration can retain an existing assignment. A new assignment to it
  is refused. Removing an iteration clears its assignments.
- Field keys are stable, lower-case ASCII identifiers. The server reserves
  built-in keys including `status`, `note`, `archived` and `version`.
  Updating a single-select options list leaves historical values readable.
  Removed options cannot be newly assigned. Deleting a field clears its
  stored values. Clearing values or iteration assignments leaves the
  existing built-in status and archive flag in place.
- Definitions and roles use the project version. Item and draft changes use
  their own versions. Pass `--expected-version` to enforce the version you
  already read. On a version conflict, fetch the current record and decide
  whether to retry. Moving an Issue increments the linked item version and
  preserves its ID and planning values.
- `projects list --search QUERY` matches visible names and descriptions.
  `projects item list PROJECT --search QUERY` matches visible titles, notes
  and field values. Search totals reflect matching visible items. Use
  `--all --jsonl` to export the same filtered data across pages; `--fields`
  and `--jq` apply to the exported records.
- `--query` accepts `is:issue`, `is:pr`, `is:open`, `is:closed`,
  `is:merged`, `status:`, `assignee:`, `label:`, `source-repo:`, and
  `archived:`. Quote values with spaces using single or double quotes.
  A backslash escapes the next character. The original implicit AND query
  joins bare words into a search phrase. It requires `project_item_query`.
- Boolean queries support uppercase `OR`, explicit `AND`, and prefix
  `-` on a single condition. Negation binds first, then implicit or
  explicit AND, then OR. Quote adjacent words to search for a phrase.
  The grammar has no parentheses for grouping. Counts and page totals
  use the visible matching item set, with one entry for each matching
  item. `--archived true|false` applies to the whole query, and an
  `archived:` condition applies to its OR branch. With neither filter,
  both active and archived items are candidates. Other standalone filters
  apply to the whole result. Queries allow up to 1000 characters and
  advanced queries allow up to 32 terms and operators. Boolean and numeric
  queries require `project_item_boolean_query`.
- Use `field create --type number` for exact decimal fields and
  `item plan --field estimate=-2.5` or `draft edit --field estimate=-2.5`
  to write values. Number strings allow at most 18 integer digits and 9
  fractional digits, with optional minus. Values are normalized without
  rounding. Zero is a value, including input such as `-0.000`. Use
  `--clear-field estimate` for a missing value. Read values under
  `field_values` in `item view --json` or `draft view --json`, or select
  the field as a column. Number field creation requires
  `project_number_fields`.
- Query by stable field key with `field:estimate:2.5` or compare with
  `=`, `<`, `<=`, `>` and `>=`. For example,
  `--query 'field:estimate:-2.5..10 OR status:done'` accepts both range
  endpoints. `field:estimate:empty` matches missing values. Missing
  values fail numeric comparisons, so a negated comparison includes
  them. A numeric query against an unknown or non-number field returns
  an error. Quoting the full shell argument keeps comparison operators
  from being interpreted by the shell.
- `--field NAME` and `--field-id KEY` add planning columns to the table by
  exact field name or stable key. Repeat either flag for additional columns.
  Use `projects field list PROJECT` for the names and keys. The built-in
  Status column has key `status`. JSON formats continue to expose
  `field_values` by key.

With Issue and PR commands, use `--project org:acme:name:42` on create or
`--add-project org:acme:id:ID` and `--remove-project org:acme:id:ID` on edit.
The existing `--projects` view includes visible links by stable object ID.
On a partially completed multi-request link operation, use the recovery
command printed by ifg after inspecting existing links. The same object
number can identify an Issue and a PR in one repository.

## Drafts and templates

Draft IDs belong to the project's draft collection. A draft has a project,
title, status, version and optional body and planning data. It acquires a
linked Issue only after conversion.

```sh
draft=$(ifg projects draft create name:42 "Investigate startup" --org acme --json --jq .id)
ifg projects draft edit name:42 "$draft" --org acme --field priority=urgent
ifg projects draft view name:42 "$draft" --org acme --json
ifg projects draft archive name:42 "$draft" --org acme
ifg projects draft restore name:42 "$draft" --org acme
ifg projects draft convert name:42 "$draft" acme/app --org acme --no-input --yes
ifg projects draft list name:42 --org acme --include-converted --json
```

A successful conversion commits the Issue, number claim, event, project item,
planning values and conversion receipt together. Retry with the same draft
and target repository after an interrupted response. A confirmed conversion
returns the existing Issue and item even when retried with the original
draft version. If the result has since become inaccessible, the retry fails
without creating another Issue. Restore an archived draft before converting it.

Use any accessible project as a structure template. The destination must be a
namespace where you can create projects.

```sh
ifg projects copy name:42 --from-org acme --org platform --name "Next quarter"
ifg projects field list "Next quarter" --org platform
ifg projects iteration list "Next quarter" --org platform
```

Copy creates an open project with the name and optional description you supply.
It copies field definitions, current options and iteration name/date ranges.
See `projects copy --drafts` for copying unconverted drafts with their planning values.
Items, drafts, assignments, notes, members and role grants stay with the
source. The destination's organization managers inherit access as usual.

## Compatibility and errors

Organization and planning requests check the server's project capability
endpoint before a request that depends on the new semantics. Upgrade
IronForge when the required capability is missing. Use `--org` and explicit
selectors in automation. An ID from another namespace yields not found.
Authorization errors exit 4, not found exits 8, invalid command usage exits 2
and version or other server conflicts exit 1. Deleting a role, field or
iteration and converting drafts require `--yes` in non-interactive runs.

The server migrations are `m20261226_120001_organization_projects`,
`m20261226_120002_project_planning` and `m20261226_120003_project_drafts`.
Take a pre-upgrade backup. To downgrade, stop the upgraded server and restore
that backup to a separate instance before switching traffic. Export data
created after the backup while the upgraded server is still running if it
needs to be retained.

## Isolated verification

Build the E2E image from a clean IronForge commit using `git archive` and the
build arguments in [the E2E runner guide](ci-e2e-runner.md). Start disposable
storage, bind HTTP to a dedicated loopback port and clear inherited tokens and
service URLs. For restart coverage, set `IFG_E2E_CONTAINER` to the name of the
temporary container. Use the prefix `ifg-p2-org-projects-e2e-` and Docker label
`dev.ironforge.test=ifg-p2-org-projects`; the test checks the label and port
before restarting it.

```sh
env -u IFG_E2E_PAT -u IRONFORGE_PAT \
  CARGO_BIN_EXE_ifg="$PWD/target/debug/ifg" \
  IFG_E2E_URL="http://127.0.0.1:$PORT" \
  IFG_E2E_BUILD_COMMIT="$IRONFORGE_COMMIT" \
  cargo test --locked -p ifg-e2e --test p2_org_projects -- \
    --ignored --nocapture --test-threads=1
```

The suite creates its own accounts and tokens, verifies the full server
build commit and clean-build flag, and runs the actual ifg executable.
