# Project associations, templates and recovery

Project commands operate in the personal namespace by default. Select an
organization with `--org` and use `id:ID` when multiple projects share a name.

```sh
ifg projects link 42 --repo alice/service
ifg projects link 42 --team acme/platform --org acme
ifg projects links 42 --org acme --json
ifg projects unlink 42 --team acme/platform --org acme
```

Associations require project management and separate write access to the
repository or administration of the team's organization. Team associations
require a project in that organization. The list shows targets you currently
have access to. An association does not grant permissions or import any items.
Identical repeats return `changed: false`. Use `projects item` to work with
references to individual issues and pull requests.

```sh
ifg projects template 42 --org acme
ifg projects list --org acme --templates --all --jsonl
ifg projects copy 42 --from-org acme --org acme --name "Next release"
ifg projects copy 42 --from-org acme --org acme --name "With drafts" --drafts
ifg projects template 42 --org acme --unset
```

The template marker helps find reusable projects. Copy works for any visible
source. A copy starts as an open project with the source field and iteration
definitions. Use `--drafts` to include unconverted drafts with their field
values and mapped iterations. Copies exclude source grants, associations,
real issues and pull requests, and draft conversion receipts.

```sh
ifg projects delete id:42 --org acme --yes
ifg projects deleted --org acme --all --json
ifg projects restore id:42 --org acme
```

Deletion requires confirmation. In scripts, use `--yes` with `--no-input`.
Project managers using unrestricted credentials can list and restore deleted
projects. Recovery keeps the original ID, state, items, drafts, links and
grants. A deleted project is hidden from project reads and writes, search,
and Issue/PR project memberships. Rename or delete any active project of
the same name in that namespace before restoring. The delete, restore and
template commands support `--expected-version` when a script needs to act on
a version it already read.

New lifecycle commands and explicit draft copying require a server
advertising `project_lifecycle`. Structure-only copying continues to work on
servers which advertise `project_structure_copy`.
