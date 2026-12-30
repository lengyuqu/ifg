**English** | [简体中文](README.zh-CN.md)

# ifg

The command-line client for [IronForge](https://github.com/lengyuqu/ironforge): work with repositories, issues, PRs, CI and releases from the terminal over the REST API, the way GitHub's `gh` and Gitea's `tea` do for those services.

> v0.17.0 adds multi-agent batch coordination, resource budgets and handoff reviews. Pair it with IronForge 0.12.0 for collaboration group discovery, team reviews and repository governance.

## What is IronForge, and where does `ifg` fit?

`ifg` is useless on its own: it is a client, and the server it talks to is **IronForge** — a self-hosted Git hosting platform written in Rust and deployed as a single server binary (plus its static web assets). If you have not seen IronForge before, this section is the missing context for everything below.

**IronForge is a Git hosting platform** in the same family as GitHub, GitLab, Gitea and Forgejo. It provides repositories (HTTP and SSH), issues, pull requests and code review, wikis, releases and package assets, CI/CD pipelines, organizations and teams, notifications, audit logs, code search, and a web UI. Its distinguishing goal is to be **designed for AI-agent programming** rather than only for humans clicking in a browser:

- **Agents are first-class principals.** An agent is its own account (`kind = agent`) owned by a human, with permissions capped by that owner's; agents have no human login path, cannot approve PRs, and cannot create repositories or organizations.
- **Least-privilege tokens.** PAT scopes form a ladder `repo:read` < `repo:collab` < `repo:write` < `repo`; a token can be narrowed to specific repositories (`repos`) and branch patterns (`refs`, e.g. `agent/*`).
- **Retry-safe, previewable writes.** File commits, PR creation and merges accept `dry_run`, `expected_sha` (a moved branch returns `409 REF_ADVANCED`) and `Idempotency-Key`; batch commits turn N file changes into **1 commit = 1 CI run**.
- **A short "change → push → watch CI → fix" loop.** Long-polling CI waits, incremental/tail logs with `failure_summary` on failed jobs, a repository event log with long polling (no public webhook needed), and a token-budgeted aggregated PR context.
- **Token-efficient code reading.** AI-oriented endpoints (repository summary, paged file tree, code search), a symbol definition index, and windowed file reads.
- **Multi-agent collaboration.** Sessions around tasks, with messages, blocking declarations, handoffs, structured Q&A, immutable decision records, task dependencies, completion conditions and recovery context — humans step in through the web UI.
- **MCP-native access.** `ironforge-mcp` exposes the API as MCP tools (stdio and streamable HTTP) so coding agents can call IronForge without shelling out.

So the division of labour is:

| Piece | Role |
|---|---|
| **IronForge server** (`ironforge serve`) | The platform itself: Git storage, database, web UI, REST API, CI runners. Self-hosted; you deploy and operate it. |
| **`ironforge` binary** | Server/operations tooling: `serve`, `migrate`, `backup`/`restore`, `create-user`, `create-repo`, `runner`, … Connects straight to the database and disk. |
| **`ironforge-mcp` binary** | Model Context Protocol server: exposes IronForge's API to coding agents as MCP tools. |
| **`ifg` (this repo)** | The **human-and-script-facing CLI**: a small pure-HTTP client over the same public REST API, like `gh` for GitHub or `tea` for Gitea. |

**What `ifg` deliberately is not.** Unlike the `ironforge` binary, `ifg` never touches the database, does no operations work (`serve`, `migrate`, `backup`, runners), and needs no server-side installation: it is a single portable executable that calls the public REST API with a personal access token (PAT), so it can be installed on any laptop, container or CI runner that can reach the server. It also does not replace the web UI or `ironforge-mcp` — it covers the same API from a terminal, which is what you want for scripts, CI jobs and quick checks.

**You need an IronForge server to use it.** Point `ifg` at an existing deployment (`ifg auth login --host https://your-forge.example.com`) or stand one up yourself — see the [IronForge repository](https://github.com/lengyuqu/ironforge) for the single-binary and Docker deployment instructions. To verify the connection end to end afterwards, run `ifg doctor`.

## Installation

Release artifacts: tar.gz for four targets — macOS (arm64/x86_64) and Linux (musl static, arm64/x86_64) — plus a Windows (x86_64) zip and a `SHA256SUMS` file. See
[Releases](https://github.com/lengyuqu/ifg/releases).

Homebrew:

```bash
brew tap lengyuqu/ifg https://github.com/lengyuqu/homebrew-ifg.git
brew install lengyuqu/ifg/ifg
```

Scoop (Windows):

```powershell
scoop bucket add ifg https://github.com/lengyuqu/scoop-ifg.git
scoop install ifg
```

Package repos: `lengyuqu/homebrew-ifg` (tap) and `lengyuqu/scoop-ifg` (bucket). The manifest source and release sync scripts live in this repo at `scoop-ifg/bucket/ifg.json`, `scripts/bump-scoop.sh` and `scripts/bump-tap.sh`.

SSH clone: `ifg repo clone OWNER/NAME --ssh` (`ssh://git@HOST:2222/...`; override the port with `IRONFORGE_SSH_PORT`).

Manual installation:

```bash
# Download the tar.gz for your architecture and the SHA256SUMS from the same Release
archive='ifg-0.17.0-<target>.tar.gz'  # replace with the actual file name
if awk -v f="$archive" '$2 == f { print; n++ } END { if (n != 1) exit 1 }' SHA256SUMS > "$archive.sha256" &&
   shasum -a 256 -c "$archive.sha256"; then
  tar xzf "$archive" && sudo mv ifg /usr/local/bin/
else
  echo 'checksum verification failed or no unique entry found; not installing' >&2
fi
```

Windows (PowerShell):

```powershell
$archive = 'ifg-0.17.0-x86_64-pc-windows-msvc.zip'
$entries = @(Get-Content .\SHA256SUMS | Where-Object { $_ -match ('^[0-9a-fA-F]{64}\s+\*?' + [regex]::Escape($archive) + '$') })
if ($entries.Count -ne 1) { throw 'no unique checksum entry found; not installing' }
$expected = ($entries[0] -split '\s+')[0]
if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $expected) { throw 'SHA-256 mismatch; not installing' }
Expand-Archive -LiteralPath $archive -DestinationPath C:\tools\ifg
# Add C:\tools\ifg to PATH; exit any running ifg.exe before upgrading
```

From source (musl cross-compilation needs `zig` + `cargo-zigbuild`):

```bash
scripts/release.sh   # build artifacts for four targets into dist/
cargo install --git https://github.com/lengyuqu/ifg.git ifg
```

## New in v0.17.0

Use [IronForge 0.12.0](docs/ci-e2e-runner.md) for server features. Keep batch records outside build directories to resume local work.

- [Dispatch work](docs/collab-dispatch.md), [record focused checks](docs/collab-checks.md) and [check for conflicts](docs/collab-preflight.md) before integration.
- [Find a batch or a collaboration group](docs/collab-discovery.md) from a new terminal. Review [snapshot differences](docs/collab-snapshot.md) and [resource estimates](docs/collab-budget.md) before resuming.
- Share a [handoff bundle](docs/collab-bundle.md) for [independent review](docs/collab-audit.md). Budget suggestions do not clean up files or change concurrency.
- Request team reviews, manage organization branch rules and explicitly grant maintainers permission to update a fork PR.

- Use [`--strict-gh`](docs/p1-cli-automation.md) to catch common script migration mistakes before dispatch. Choose `--jq` for jq expressions, `--fields` for field selection, and an explicit `-X GET` or `-X POST` with API fields.
- [Issue and PR shortcuts](docs/p1-issue-pr-actions.md) include same-host Issue URLs, `-L` for list limits, `pr merge --match-head-commit`, and browser views for Issue lists, PR lists and PR diffs.
- Use `run list`, `run view` and `run watch --exit-status` for existing runs. Start a new run with `ci run` or `workflow run`.
- Use `issue artifact download` for document export and `issue artifact history` to inspect revisions. Deleting an artifact moves it to the recycle bin. Restoring a revision creates a new version.

## New in v0.16.0

For the new queries and writes, use [IronForge 0.11.0](docs/ci-e2e-runner.md).

- Use `board` for repository boards and `projects` for personal or organization projects. The legacy `project` alias still targets boards. [Project roles and visibility](docs/p2-org-projects.md) govern project access. Source repositories are checked separately.
- Use [advanced list queries](docs/p1-query-filters.md) with `issue list --query 'is:open author:@me'` or `pr list --query 'is:open review:approved'`. The existing `-S` still matches literal text.
- Run `pr status --conflict-status` to distinguish conflicts from pending checks. A dismissed approval stops counting toward the required review total. See [machine output and old-server behavior](docs/json-compatibility.md).
- Select a branch with `repo view --branch` and use `repo fork --fork-name NAME --default-branch-only` for a named fork containing only the default branch.
- Search a user's or organization's readable repositories with `search code "retry" --owner acme` or `search commits "fix" --owner acme`. [Owner search](docs/p2-owner-search.md) covers up to 128 repositories and pages through the first 100 hits.
- Use `issue artifact` for versioned documents and links. Use `issue develop 42 --branch-repo acme/client` to create a development branch in another repository where you have write access. Both repositories must be writable. With the matching IronForge build, renaming a branch with `ifg branch rename` updates its Issue link. Deleting that branch removes the link. A development branch name can contain up to 255 characters, with at most 255 UTF-8 bytes in each path component.
- Match a complete expanded cache key with `cache list --key build-linux` or its SHA-256 digest with `--key-hash`.

## New in v0.15.0

Restore [projects and drafts](docs/p2-project-lifecycle.md) and [typed issues](docs/p2-issue-lifecycle.md). Set the default merge method with `repo edit`. Automatic source branch cleanup is off by default. [Release target edits and tag cleanup](docs/p2-release-targets.md) check Git object identity. Deleting a release keeps the tag unless you request `--cleanup-tag`.

Use the [matching server build](docs/ci-e2e-runner.md) for [interrupted writes and attachment recovery](docs/p1-recovery.md), [PR reviews, diffs and rebasing](docs/p1-pr-review-flow.md), [advanced search and saved filters](docs/p1-query-filters.md), and [automation and diagnostic retries](docs/p1-cli-automation.md). Read the recovery record before repeating an uncertain write. Repository size filters use sampled file bytes on the default branch.

## New in v0.14.0

Use the [matching IronForge build](docs/ci-e2e-runner.md) for [project links and archives](docs/p1-project-links.md), [issue closure and PR discussion controls](docs/p1-issue-pr-actions.md), [cross-repository search and output](docs/p1-search-output.md), and [event subscriptions, CI caches and Git options](docs/p1-automation-git.md).

Teams can use [organization projects](docs/p2-org-projects.md), [scoped CI configuration](docs/p2-ci-scopes.md) and [organization grants](docs/p2-org-grants.md). [Build provenance](docs/p2-build-provenance.md) verifies the connection between a successful workflow upload and a release asset independently of publisher trust.

## New in v0.13.0

Version 0.13.0 added [personal cross-repository projects](docs/p2-projects.md), [default releases and trusted signatures](docs/p2-release-trust.md), [credential diagnostics and reauthorization](docs/p2-auth-refresh.md), and [collaboration templates and the MCP registry](docs/p2-collab-registry.md). The guides are in Chinese. Use `ifg projects` for cross-repository tracking. The singular `ifg project` remains an alias for `ifg board`. See the [E2E baseline](docs/ci-e2e-runner.md) for the matching IronForge build.

## Quick start

```bash
ifg auth login --host https://your-forge.example.com --web  # approve in the browser
# To paste a PAT at a hidden prompt, omit --web.
ifg version                                            # client + server version
ifg repo create demo --init
ifg repo create demo --init --readme default --license mit --gitignore rust,python   # README/LICENSE/.gitignore templates
ifg repo create notes --template yourname/starter        # copy a repository marked as a template
ifg repo template list                                  # templates you can start from
ifg repo template options --kind gitignores              # available template keys
ifg repo template set -R yourname/demo --enable          # mark/unmark a template (admin)
ifg repo read-dir -R yourname/demo --ref main              # list a directory at a branch/tag/SHA
ifg repo read-file -R yourname/demo "docs/a b.md" --ref refs/tags/v1 --output out.md
ifg repo gitignore view rust                               # template content (also `license`)
ifg repo list --visibility public --no-archived --fork=false
ifg repo list --language Rust --no-archived               # matches indexed source files
ifg repo view yourname/demo --branch release/next --web
ifg repo create docs --homepage https://example.org/docs
ifg repo edit yourname/docs --clear-homepage
ifg repo fork group/demo --fork-name demo-fork --default-branch-only --clone
ifg repo clone yourname/demo-fork --upstream-remote-name group
ifg repo create demo --source . --push --remote ironforge  # publish an existing local repo
ifg browse -R yourname/demo --file "docs/a b.md" --ref main --lines 3-7 --no-browser
ifg repo rename demo2 --yes                              # rename + print git remote set-url hint
ifg repo archive --yes && ifg repo unarchive --yes       # read-only until an admin unarchives
ifg repo sync --fork -b main                             # server-side fork fast-forward from upstream
ifg repo collaborators list -R yourname/demo            # direct collaborators with user/record IDs
ifg repo collaborators add alice --permission read -R yourname/demo
ifg repo collaborators set alice --permission write -R yourname/demo
ifg repo collaborators remove alice -R yourname/demo   # interactive confirmation; scripts can pass --yes
ifg repo deploy-key list -R yourname/demo               # repository deploy keys (admin)
ifg repo deploy-key add ~/.ssh/deploy.pub --title ci -R yourname/demo   # read-only unless --allow-write
ifg ruleset list -R yourname/demo                       # branch and tag protection rules (not GitHub rulesets)
ifg ruleset check main -R yourname/demo                 # read-only push preflight: allowed / denied / unknown
ifg ruleset view 1 --kind branch -R yourname/demo       # IDs are per kind; tag rules use --kind tag
ifg issue list -R yourname/demo
ifg pr checkout 12 --worktree ../wt-12 --branch review-12  # same-repo/fork PR in its own worktree; falls back to refs/pull when the branch is gone
ifg pr checkout https://forge.example.com/alice/demo/pull/12 --detach
ifg pr view 12 --comments                              # includes inline review comments
ifg pr create -t "Title"                               # head defaults to the current branch; refuses unpushed commits
ifg pr create -t "Title" --body-file body.md --reviewer alice --milestone v1 --dry-run
ifg pr edit 12 --title 'New title' --ready             # retitle and mark ready for review
ifg pr edit 12 --milestone v1 --remove-label wip --add-assignee @me  # milestone, incremental labels/assignees, --base
ifg pr close 12 && ifg pr reopen 12                    # close, reopen
ifg pr comment 12 -b 'Please check the test results'   # post a general comment
ifg pr comment 12 --edit-last -b 'updated comment'       # edit your latest general comment (--delete-last/--create-if-none)
ifg pr comment 12 -b 'fix this' --path src/a.rs --line 10 --suggestion 'let x = 1;'  # inline comment or suggestion
ifg pr resolve 12 7 --reopen                           # resolve or reopen an inline thread
ifg pr suggestion preview 12 9                         # preview an apply-plan on the server; apply with `pr suggestion apply`
ifg pr diff 12 --patch | git apply                     # already-applied-safe unified patch (binary/truncated diffs fail)
ifg pr diff 12 --name-only                             # changed paths only
ifg pr reviews 12                                      # list reviews and their general comments
ifg pr reviewers add 12 alice                          # request a personal review
ifg pr reviewers add 12 my-org/backend                 # request a team review
ifg pr reviewers list 12                               # show both kinds
ifg pr queue list                                      # merge queue; add/remove also available
ifg pr queue add 12 --expected-head <SHA>              # bind the entry to the reviewed head; a moved head fails it with a reason
ifg pr revert 12 --mainline 1                          # revert a merged PR on a new branch and open a revert PR (never writes the default branch)
ifg pr merge 12 --disable-auto                         # turn auto-merge off
ifg pr checks 12                                       # exit 0 on success, 1 on failure, 8 while pending
ifg pr merge 12 --squash --expected-head <SHA>         # merge only while the head still is the reviewed full SHA; returns 409 REF_ADVANCED when it moved, never retries
ifg pr readiness 12                                    # merge preflight: conflicting files, protection rules, missing checks; --json ready is true/false/null and the exit code is always 0
ifg pr update-branch 12 --expected-head <SHA>          # merge the base branch into the PR head; a moved head returns 409 REF_ADVANCED, conflicts return 409 MERGE_CONFLICTS
ifg commit create --branch main --expected-sha <SHA> -m 'Batch changes' --files ops.json   # no checkout needed: commit many file changes at once (create/update/delete/move)
git diff | ifg commit apply-patch --branch fix --expected-sha <SHA> --patch-file -   # apply a unified diff as one commit
ifg commit cherry-pick <SHA> --branch release --expected-sha <TIP> --dry-run          # preview only; same for revert
ifg branch delete feature/old --expected-sha <SHA> --yes                              # delete a branch (the server refuses the default branch, protected branches and branches with open PRs)
ifg ci logs 7 --follow                                 # streaming WebSocket log (resumes after a drop; falls back to polling without WS)
ifg ci logs 7 --failed                                 # full logs of every failed job, segmented by job id/name/reason
ifg ci view 7 --log-failed                             # bounded failure summaries for failed jobs
ifg ci view 7 --job build --log                        # one job's full sanitized log (same header/exit codes as ci logs)
ifg ci view 7 --attempt 2 --json                       # frozen historical attempt (whole retry or single-job rerun)
ifg ci view 7 --web                                    # open the run in the browser
ifg ci runs --commit <full-sha> --event push --workflow <id> --user alice --created 2026-12-22  # merged filters before pagination
ifg ci delete 7 --yes                                  # delete a finished run and all its artifacts (refuses active runs)
ifg ci environment list                                # deployment environments and approval gates (admin writes)
ifg ci retention show                                  # artifact/cache retention policy
ifg ci retention preview                               # expired artifacts/caches without deleting
ifg ci retention set --artifact-days 30 --cache-days 14
ifg secret import --file secrets.env                   # validate whole dotenv first; values are never printed
ifg cache list --ref main --created 2026-12-22        # exclusive and shared entries
ifg ci run --ref refs/heads/main --wait --timeout 600  # trigger and wait; a commit SHA also works
ifg ci wait 7 --timeout 600                            # wait for an existing pipeline
ifg ci watch 7 --compact --timeout 600                 # plain progress on stderr; final JSON on stdout like ci wait; compact omits successful jobs
ifg ci retry 7 --failed                                # rerun only failed jobs individually; --job <id|unique-name> for one; no whole-pipeline fallback
ifg ci play 7 deploy                                   # start a manual job (environment approvals still use ci approve)
ifg ci artifacts 7 -R yourname/demo                    # list a pipeline's artifacts (id, name, size, job)
ifg ci download 7 report.txt --dir ./out -R yourname/demo  # stream one artifact by id or exact name; refuses overwrite without --clobber
ifg ci download 7 --pattern '*.txt' --dir ./out -R yourname/demo  # glob-matched batch download; duplicate names refused, no traversal/overwrite
ifg ci artifact delete 7 report.txt --yes -R yourname/demo  # delete one artifact of that pipeline (by id or exact name)
ifg secret set DEPLOY_TOKEN --file ./token.txt -R yourname/demo  # value from file/stdin/hidden prompt; never printed
ifg secret list -R yourname/demo                       # secret names and timestamps only
ifg variable set MODE prod --environment production -R yourname/demo  # plain config; environment scope overrides repository scope
ifg variable get MODE --environment production -R yourname/demo
ifg variable delete MODE --environment production --yes -R yourname/demo
ifg cache list -R yourname/demo                        # repository admin; cache id, key SHA-256 and size
ifg cache delete 4 --yes -R yourname/demo               # repository admin; runner tokens are refused
ifg workflow list                                      # the repository's workflow *definitions* (id, source, triggers, enabled) — not runs; `ci runs` lists runs
ifg workflow view .gitea/workflows/ci.yml              # one definition: declared inputs and their types, jobs, enabled state; a name shared by two files is refused, pass the id
ifg workflow run release --input target=staging        # run one workflow by hand (needs `on: workflow_dispatch`); prints the pipeline number for `ci wait`; undeclared or mistyped inputs are refused before anything runs
ifg workflow disable release --yes                     # stop its triggers (asks for confirmation); state is stored per repository and survives pushes
ifg workflow enable release                            # let its triggers run again
ifg events list -R yourname/demo --since 40            # repository events: one read of events after --since; next cursor goes to stderr
ifg events watch -R yourname/demo --jsonl              # follow the event log: one JSON event per line; reconnects, dedupes, exits cleanly on Ctrl-C
ifg label create bug -c ff0000 -d "Broken"             # labels
ifg milestone create v1 --due 2026-12-31               # milestones
ifg issue edit 3 --label bug --milestone v1 --assignee alice
ifg doctor                                             # one-command self-check: host/token/scopes/version/streaming
ifg capabilities -R yourname/demo --has discovery         # server contract version and capability list; --has only returns an exit code (0 present / 1 absent)
ifg schema pr merge                                    # JSON description of the command tree (arguments, --json support, read/write effects); no login needed
ifg mcp config --client claude-code                    # print an MCP client config (without the token; export IRONFORGE_PAT yourself)
ifg mcp doctor                                         # self-check whether the MCP server can be used here (server declaration, binary, IRONFORGE_PAT); never runs it
ifg status                                             # the current branch's PR + recent pipeline runs
ifg status --all --json                                # cross-repo summary: assigned issues, review requests, authored open PRs, failed/pending CI, unread notifications (no checkout needed)
ifg issue status --org acme                            # issues assigned to you in one organization
ifg search "login timeout" --type issue                # global search (repo / issue / wiki); unchanged legacy form
ifg search issues "timeout" --state open --label bug   # one type, with the filters that type has; also repos / prs / wiki
ifg search prs "retry" --state merged --author @me     # merged PRs only: merged is distinct from closed, and from an issue with the same number
ifg search prs --review-requested @me --checks pending # PRs awaiting your review whose head commit CI is pending; --checks is pending/success/failure
ifg search issues --no-assignee --no-label             # issues with no assignee and no label
ifg search issues --include-prs --visibility public --language Rust  # issues and PRs in public repositories with Rust in the code index
ifg search -- code                                     # a query spelled like a subcommand needs the `--` escape
ifg search commits "fix" --ref main --path src/        # commits of one repository (needs -R or a checkout); --path uses git history simplification
ifg search commits --owner acme --committer-name "Build Maintainer"  # exact Git committer name
ifg search code "needle" --language rust               # indexed default branch (needs -R or a checkout)
ifg search code "needle" --ref topic --path src/       # bounded literal search of a Git tree
ifg context repo                                       # AI context: repository summary (--json prints the server object unchanged)
ifg context tree src --ref main                        # one page of the file tree; continue with --cursor
ifg context search "retry" --limit 10                  # code search (default branch only)
ifg context map src --budget 2000                        # repository code map: files and declarations ranked by importance (budget 64–32000 tokens, default 4000)
ifg context symbols Greeter                              # symbol definition lookup (exact matches first, prefix candidates tagged [name_match])
ifg context symbols --path src/lib.rs                    # list every declaration in a file
ifg context index                                        # rebuild the code-search and symbol index of the default branch (needs write access); --commit picks a commit or branch
ifg context pr 12                                      # aggregated PR context object (server default budget)
ifg context pr 12 --budget 2000                        # request a server budget (tokens, 500–50000); omit it for the server default
ifg context issues --state closed --limit 10           # AI context: issue summary list (--state open|closed)
ifg context prs --state merged                         # AI context: PR summary list (--state open|closed|merged)
ifg notifications                                      # notification list; notifications count shows unread only
ifg notifications prefs list                           # notification preferences: defaults plus your explicit overrides
ifg notifications prefs set --event push --channel email --off   # turn off globally; add -R OWNER/NAME to scope it to one repository (--on turns it back on)
ifg agent create bot --description "CI helper"           # create an agent account under your name (<you>-agent-bot)
ifg agent token create <you>-agent-bot --name ci --allow-repo me/demo --allow-ref 'agent/*' --token-file ./bot.token   # the token is written only to a new file (0600), never printed
ifg draft create agent/42/ --ttl 2h                    # reserve a draft branch directory: pushes trigger no webhooks or mail; cleaned up after expiry
ifg org list                                           # organizations; org members / add-member / remove-member
ifg org create acme -d "Acme team"                      # create an organization; members use --role
ifg issue create --editor                              # write the title and body in $EDITOR
ifg pr list -q '{{.number}} {{.title}}'                 # lightweight template output (lists render per row)
ifg issue view 3 -q '{{range .labels}}{{.}} {{end}}'    # range over nested arrays
ifg api users/me --jq '.username' --jq-raw             # process a GET response with the system jq
ifg wiki create 'Usage guide' --file README.md -R yourname/demo
ifg wiki view 'Usage guide' -R yourname/demo
ifg wiki edit 'Usage guide' --file - -R yourname/demo      # read from stdin and replace the page content
ifg wiki edit 'Usage guide' --file page.md --expected-version '12:34' -R yourname/demo  # use the version read earlier
ifg repo edit -R yourname/demo --description "New description" --visibility private --default-branch main
ifg wiki history 'Usage guide' -R yourname/demo
ifg wiki delete 'Usage guide' -R yourname/demo             # interactive confirmation; scripts can pass --yes
ifg release create v1.0.0 -n "Notes" dist/pkg.tar.gz     # create a release and stream-upload assets
ifg release create v1.1.0 --generate-notes --verify-tag # notes from commits since the last published release
ifg release create v1.1.0 --generate-notes --notes-start-tag v1.0.0 -n "Intro" --draft --prerelease
ifg release edit v1.0.0 -n "Revised notes" --prerelease       # edit notes/mark prerelease
ifg release delete-asset v1.0.0 pkg.tar.gz --yes         # delete one asset by exact filename (asks unless --yes)
ifg release download v1.0.0 -p 'pkg*'                   # checks size and any recorded SHA-256 before saving
ifg release download -p 'pkg*' -D dist                   # omit TAG: latest published stable release (drafts/pre-releases skipped)
ifg release view                                           # latest published stable release
ifg release download v1.0.0 --archive zip --dir src       # source archive of the release target commit
ifg release verify v1.0.0 --json                          # manifest + tag source report (no publisher signature)
ifg release verify-asset v1.0.0 dist/pkg.tar.gz           # local file vs release manifest
ifg issue list --author alice --milestone v1 --search timeout  # author, milestone and text filters
ifg search issues timeout --milestone v1 --mentions @me --participant alice --archived=false --owner acme
ifg search issues timeout --owner acme --owner beta        # cross-repository namespace scope
ifg search issues timeout --items --jsonl --fields number,title  # explicit per-result JSONL
ifg search issues timeout --items --list-fields             # discover nested field paths
ifg issue template list                                   # discovered templates on the default branch
ifg issue create --issue-template bug-report --attach evidence.txt
ifg issue create -t "Follow-up" --parent 1 --child 2 --blocked-by 3 --blocks 4
ifg issue pin 3 && ifg issue lock 3                     # pin to the top; lock conversation
ifg issue develop 3 --base main                         # create and link a branch (default issue-3-<slug>)
ifg issue develop 3 -R team/source --branch-repo team/target
ifg issue develop 3 --checkout                          # also fetch and check the branch out locally
ifg issue develop 3 --worktree ../issue-3               # or check it out in a linked worktree
ifg issue develop 3 --list                              # list linked development branches
ifg issue relation 12                              # parent, children, blocks, blocked_by
ifg issue relation set-parent 12 3                 # make #12 a child of #3
ifg issue relation add-dependency 12 7             # #12 is blocked by #7
ifg issue relation remove-dependency 12 7 --yes
ifg issue relation clear-parent 12 --yes
ifg issue transfer 3 teammate/target --yes              # transfer to another repository (asks unless --yes)
ifg board list -R yourname/demo                         # repository boards
ifg board view "Sprint 1" -R yourname/demo              # columns, cards and linked issues
ifg board card add "Sprint 1" "To Do" --issue 3 --note "fix login"
ifg board card edit "Sprint 1" 12 --clear-issue         # unlink an issue (JSON null)
ifg board card move "Sprint 1" 12 --column Done --position 0
ifg board card reorder "Sprint 1" Done 12 13            # complete new order of the column
ifg project list -R yourname/demo                       # alias for `ifg board`
ifg auth setup-git --host https://your-forge.example.com   # passwordless git clone/push
```

For `issue create`, `-T/--issue-template` selects a name, unique filename or full repository path. For `pr create`, use `-T/--pr-template FILE` for a local file or `--repo-template` for the target repository's default template. Do not combine PR template input with an explicit body. Issue body flags still override template content. Use `--editor` to edit the initial text. Recovery uses the saved input, so do not pass template options with `--recover`.

On these two commands `--template '{{.number}}'` and `-q` format output. Ambiguous literal formats are refused before creation. Use `--output-template 'created'` for literal output.

Wiki editing requires server-side version protection. When `--expected-version` is not given, `ifg` reads the latest version before committing and only protects against concurrent changes after that read; if the body is based on an earlier read, save the version from `ifg wiki view --json` and pass it explicitly. `repo edit` supports `--expected-version` too. On older servers that do not provide a version, `ifg` refuses the unprotected update.

`pr comment` without `--path` posts a general review with a body (`action=comment`); view it with `pr reviews`. `--edit-last`/`--delete-last` edit or delete only your latest general comment (`--delete-last` needs `--yes` or a confirmation; `--no-input` without `--yes` exits 2) and never touch someone else's comment or inline review threads; `--create-if-none` posts only when no general comment exists and reports `created:false` otherwise. With `--path` and `--line` (optional `--start-line`, `--side`/`--start-side`, `--suggestion`) it posts an inline review comment; `--reply-to` replies to an existing inline comment. `pr resolve <pr> <comment-id> [--reopen]` resolves or reopens the thread, and `pr suggestion preview|apply <pr> <id>...` previews (server-side, no writes) or applies suggestions. Preview needs the preview route; older servers answer 404 and nothing is applied. Inline comments remain visible through `pr view --comments`.

`--editor` accepts a `VISUAL` or `EDITOR` value with arguments, e.g. `EDITOR='code --wait'`; a program path containing spaces must be quoted, e.g. `EDITOR='"/path with spaces/editor" --wait'`. The command starts the program directly without a shell, so variables, pipes and redirections are not expanded; when the executable path itself contains spaces, you can also pass the full path on its own.

`ifg api <path> --jq '<expression>'` processes a JSON GET response with `jq` from PATH; `--jq-raw` prints string results without JSON quoting. A missing `jq`, a non-JSON response or an expression error returns nonzero. `--paginate --jq` first merges the pages into one array, then runs the expression. Commands that support `--json` also accept global `--fields A,B` (projection with `null` for missing fields; nested paths such as `user.login` build nested objects; implies JSON), `--jq '<expression>'` (runs jq on the same JSON), `--jsonl` (one compact JSON value per line; empty arrays print nothing), `--items` (search listings only: apply the structured renderer to the merged `results` array instead of the paginated envelope, so each result can be projected and printed as JSONL), `--list-fields` (or `--fields ?`: print the available dot-separated field paths) and `--strict-fields` (fail before writing when any requested path is missing). These modes and `-q/--template` are mutually exclusive as described in `docs/json-compatibility.md`. `events watch --jsonl` is streaming-only.

`ifg api` prints the server's raw bytes by default, appending no newline, and does **not** sanitize terminal control characters (its purpose is piping into jq or redirecting to a file). With an explicit `--json` or `--template` the response is parsed as JSON, a non-JSON response returns nonzero, and a valid empty response becomes `null`; templates render arrays item by item. Other subcommands strip control sequences such as `ESC` so a repository's body text cannot hijack the terminal; when viewing untrusted raw responses directly, use `--jq` or `| cat -v`.

**Raw API options (`ifg api`).** Existing scripts keep working: the default method is still GET, `-f/--field` values stay strings, `--input` keeps its JSON-body rule, and default output is still raw response bytes. New options are explicit:

| Option | Compatibility and behavior |
| --- | --- |
| `<path>` | Relative to `/api/v1/`; leading `/` and `api/v1/` are tolerated. `{owner}`, `{repo}` and `{branch}` are resolved from `-R`/the checkout and percent-encoded per path segment (a branch with `/` stays one segment). Parent segments, schemes, backslashes and fragments exit 2 before any request. |
| `-X/--method` | Default GET. Adding fields does **not** switch to POST; pass `-X POST`/`PATCH`/etc. explicitly. |
| `-f/--field KEY=VALUE` | Repeatable string field. GET appends query parameters; other methods create a JSON object of strings. Duplicate keys are rejected. |
| `-F/--typed-field KEY=VALUE` | Converts literal `true`/`false`/`null` and base-10 i64 integers; other literals stay strings. `@file` and `@-` (stdin) read file/text content as a string. Nest with `key[sub]=value` and arrays with repeated `key[]=value` (empty `key[]` creates `[]`). GET accepts scalar fields only and sends them as query text (`null` becomes `null`); nested containers are rejected before any request. Duplicate/type conflicts and more than one stdin consumer (`--input -` or multiple `@-`) exit 2 before reading stdin or sending. |
| `--input FILE` | Existing rules: non-GET only, mutually exclusive with `-f`/`-F`; JSON body; `-` reads stdin. `-H 'Content-Type: …'` overrides the default `application/json`. |
| `-H/--header NAME: VALUE` | Repeatable request header. Authorization/session, `Host`, framing and `Idempotency-Key` headers are reserved and exit 2. Header values and bodies are never logged, and errors never echo header values. |
| `-i/--include` | Writes the HTTP status line and response headers, a blank line, then the raw body. With `--silent` it prints only the status line and headers. Conflicts with `--json`, `--template`, `--jq`, `--paginate`, `--slurp` and active `--cache`. |
| `--silent` | Suppresses the body (and `--include` body); with no `--include` stdout is empty. Conflicts with `--jq` and `--template`; allowed with `--json`, pagination and cache (no stdout). |
| `--paginate` | GET only; keeps merging `data` arrays from `data`+`pagination.has_next` responses and supports plain single-page arrays and explicit `items`+`next_cursor` pages. Empty pages and repeated cursors stop with a stderr warning instead of looping; more than 200 pages is an error; a failed page exits nonzero with no partial stdout. Arbitrary JSON (including search `results`/`total`) is never guessed as a next page. |
| `--slurp` | Requires `--paginate`; emits an array of per-page item arrays (`[[…],[…]]`; a single plain array page becomes `[[…]]`). Conflicts with `--jq`, `--template`, `--include` and active `--cache`. |
| `--jq/--jq-raw` | GET only; with `--paginate` it receives the merged array; with `--slurp` rejected; conflicts with `--silent`, `--template` and `--include`. |
| `--cache DURATION`, `--no-cache` | Opt-in local cache under the config directory for anonymous public GET 200 responses only (no token configured/sent). `30s`, `60m`, `1h`, `7d`, `250ms`, composites such as `1h30m` are accepted. Requests with credentials (including token or API key query parameters), `Cookie`, custom non-representation headers, or responses with `Set-Cookie`, `Cache-Control: no-store/private/no-cache/max-age=0`, `Pragma: no-cache` or untracked `Vary` bypass the cache. Cache keys include instance, path, canonical query, `Accept`/`Accept-Language`/`Accept-Encoding`/`Origin` and CORS preflight headers when the server declares them in `Vary`, and the config directory; entries are bounded (4 MiB each, 16 MiB total), written atomically and expired entries are removed. `--no-cache` skips reads and writes and overrides `--cache`. Cache does not change write retry or idempotency rules. |

Compatibility matrix for output and pagination:

| Combination | Result |
| --- | --- |
| `--json` / `--template` + `--paginate` | Merged item array / template per merged item (existing behavior). |
| `--json` + `--paginate --slurp` | Array of per-page item arrays. `--template` + `--slurp` exits 2. |
| `--jq` + `--paginate` | jq receives the merged array; `--jq` + `--slurp` exits 2. |
| `--include` + non-paginated GET/POST | Status line/headers + body; `--include --silent` header block only. |
| `--include` + `--json`/`--template`/`--jq`/`--paginate`/`--cache` | Exits 2 before any request. |
| `--silent` + output filters | Plain `--silent` prints nothing; with `--include` headers only; `--silent --jq/--template` exits 2; `--silent --json/paginate` still validates and fetches but prints nothing. |
| `--cache` + `--include`/`--paginate`/`--slurp` | Exits 2 before any request; `--no-cache` disables caching. Cache hits run the same `--jq`/`--json`/`--template`/raw conversion as network responses. |

```sh
# Existing scripts keep working
ifg api users/me --jq '.username' --jq-raw
ifg api repos/alice/demo/issues -f state=open --paginate
ifg api repos/alice/demo/issues -X POST -f title='Crash on start' -f body='steps'

# New: placeholders, headers, include/silent
ifg -R alice/demo api 'repos/{owner}/{repo}/branches' -H 'Accept: application/json' -i
ifg -R alice/demo api repos/alice/demo/issues -X POST -F title='Typed' -F 'labels[]=bug' -H 'X-Trace: 123'
ifg -R alice/demo api 'repos/{owner}/{repo}/issues' -X POST -F title=Example -F body=@main.rs
printf 'from stdin' | ifg -R alice/demo api repos/alice/demo/issues -X POST -F title=Example -F body=@-
ifg -R alice/demo api repos/alice/demo/issues -f state=all --paginate --slurp
IRONFORGE_URL=https://forge.example.com ifg api repos/explore --cache 30m
ifg api repos/explore --cache 30m --no-cache   # force network, skip cache reads/writes
```

Unsupported server behavior: `--paginate` exits 1 with an unsupported-shape message (and no partial stdout) when the response is neither a JSON array, `data`+`pagination.has_next`, nor `items`+`next_cursor`; search `results`/`total` envelopes belong to `ifg search`. A server that ignores `cursor`/`page` repeats pages until the duplicate-cursor/empty-page stop or the 200-page cap, which is reported instead of looping. Caching is local and needs no server support; routes that require authentication or forbid caching always bypass it, and HTTP errors keep the normal exit codes (401/403 → 4, 404 → 8, others → 1).

`ifg status --json` returns an aggregate object: `repository` is `OWNER/NAME`, `branch` is the current branch, `pull` is the matching PR's raw object (`null` when there is none), `runs` is an array of the raw objects of up to the last 5 pipeline runs for the branch, and `scanned_runs` is how many runs this check examined (at most the last 500). `--template` can read the same object, e.g. `ifg status -q '{{.branch}}: {{range .runs}}{{.id}} {{end}}'`. For a branch created by `ifg pr checkout`, the saved host and repository association identifies the open PR. Runs match its head SHA in the target repository, including fork PRs. Without an open PR head, the run list for that checkout is empty. Other branches match both short and `refs/heads/` names and exclude same-named tags.

**Release assets.** Use `ifg release verify TAG --remote` to have IronForge read and hash each stored asset without adding to its download count. The default checks the manifest and tag only. Neither mode proves publisher identity. Older servers that only return metadata cannot confirm remote content.

`release create` and `release upload` preflight all local files and reject duplicate filenames before writing. On a partial failure, check `release view TAG` and retry only unfinished files. An identical retry skips an existing asset after remote verification. Use `release upload TAG FILE --clobber` to replace a file by its current ID. This requires server support for conditional PUT. A stale or ambiguous selection fails without a delete-first fallback. For historical duplicates, use the ID shown by `release view` with `release download TAG --asset-id ID`, `release verify-asset --tag TAG --asset-id ID FILE`, or `release delete-asset TAG --asset-id ID`.

`ifg release create --json` and `--template` both support attaching assets; when assets are given, the result object's `assets` array contains the raw fields of the assets uploaded in this run. Progress goes to stderr; stdout prints the result once, after everything succeeded. If an upload fails, the command returns nonzero, stderr keeps the created Release's number, and the Release and already-uploaded assets are not deleted automatically.

**Issues and releases (workflow operations).** `issue lock` limits new comments to users with write access to the repository; `pin`/`unpin`, `lock`/`unlock`, `transfer` and `develop` require write access. `issue transfer` resolves `OWNER/REPO` or `REPO` under the same owner, requires write access on both repositories, assigns a new number in the target, and keeps the old number redirecting there (`original_repo_id`/`original_number` record the origin). It refuses with 409 `ISSUE_TRANSFER_BLOCKED` instead of dropping data when the issue is on a board card, referenced by a collaboration task, has a linked development branch, or carries a label/milestone the target repository does not have; same-name labels and milestones are remapped and comments, reactions, assignees, time entries and attachments (including comment attachments) follow the issue. `issue develop` creates a branch from `--base` (default: repository default branch) with the default name `issue-<number>-<slug>`, links it, and fails if the branch exists; `--list` prints linked branches. `--branch-repo OWNER/REPO` selects the branch repository on the same server. The base is resolved there, and the caller needs write access to both repositories. The server filters out linked branches whose repositories the caller cannot read. Cross-repository list rows identify the branch repository, and checkout fetches directly from it. `--checkout` fetches and checks the created branch out in the current worktree, and `--worktree PATH` does the same in a linked worktree; both refuse existing non-worktree paths, occupied branches, and dirty/diverged updates, and if local checkout fails after creation the error names the server branch and a recovery command. `release delete-asset` matches the filename exactly within the release named by the tag: zero matches is not found, more than one is refused as ambiguous, and only the matched asset is deleted. `release create --generate-notes` previews deterministic notes (sorted by commit time then SHA) before creating: the range is `--notes-start-tag..target` or the latest published non-draft release..target; a first release lists all reachable commits and no new commits yields an explicit "No changes since …" body. `-n`/`--notes-file` text is prepended to generated notes, `--notes-start-tag` requires `--generate-notes`, `--verify-tag` aborts with exit 8 before notes or writes when the tag is absent, and `--draft`/`--prerelease` combine with all of the above. When `--target` is omitted, `--verify-tag` or `--notes-from-tag` selects the tagged commit for both notes generation and the release. Otherwise the repository default branch is used. `--target REF|SHA` resolves and stores the exact commit, `--notes-from-tag` reads the annotated tag message (or tagged commit message; requires the tag-source route), and `--fail-on-no-commits` refuses creation when a generated-notes preview reports zero new commits since an earlier published release. `release list` filters with `--exclude-drafts`/`--exclude-pre-releases` and sorts with `--order asc|desc` before `--limit`; omitting TAG on `release view`/`download`/`verify` selects the latest published stable release across all pages (drafts and pre-releases skipped, ties broken by numeric id), while an explicit tag matches exactly. `release download` also accepts `--dir`, `--output FILE` (`-` writes verified bytes to stdout), `--skip-existing`, repeatable `--pattern`, `--archive zip|tar.gz` (streams from the release target's resolved commit and requires `x-commit-sha`), and `--timeout SECONDS`; duplicate asset names, unsafe or Windows-reserved filenames, symlink targets, empty matches, stalls and hash mismatches fail without leaving temporary files or touching existing files, and partial failures keep successful files. `release verify` reports manifest failures (missing/malformed digests, duplicate filenames), tag source status and exit status, and `release verify-asset FILE...` checks one or more local files against the release manifest; both emit a JSON report even when checks fail, report digest checks separately from publisher trust (use `--require-attestation` with a trust file to require a trusted signature), and exit non-zero for missing digests, missing targets/assets, duplicate names or digest mismatches. Older servers missing these routes are reported explicitly (exit 8 on HTTP 404) with an upgrade hint. All of these commands support `--json`/`--template`; `issue transfer` and `release delete-asset` ask for confirmation unless `--yes` and refuse under `--no-input` without `--yes`.

**Issue relationships.** Use issue numbers within the selected repository. Each issue has at most one parent and can depend on multiple issues. Cycles are rejected separately in each graph. The relationship commands require the newer IronForge API. Use `ifg issue relation 12 --json` to read `updated_at` and pass it as `--expected-updated-at` on a write to reject stale versions. All four mutations support `--idempotency-key`. Remove incoming and outgoing links before transferring an issue. Closing an issue leaves its links intact.

**Issue documents and links.** Use `ifg issue artifact create 42 --title 'Release checklist' --format markdown --body-file checklist.md` for a document or `ifg issue artifact create 42 --title Runbook --url https://example.org/runbook` for a link. Use `--body` for inline text or `--body-file -` for UTF-8 from stdin. Titles are limited to 256 bytes, documents to 32 KiB and URLs to 2048 bytes. URLs must be absolute HTTP(S) addresses without credentials. Links are stored as addresses and documents are displayed as source text. Run `issue artifact list 42` for artifact IDs, `issue artifact view 42 ID --version 1` for a historical snapshot, and `issue artifact edit 42 ID --expected-version 1 --title 'Updated checklist'` to save a new version. A stale expected version fails with a conflict. Create and edit accept `--idempotency-key`. The repository must advertise issue artifact support.

Export every active artifact with `ifg issue artifact download 42 --dir notes`, or supply one or more artifact IDs after the issue number. Generated filenames start with the artifact ID and end in `.txt`, `.md` or `.url`. Link exports record the address in an Internet Shortcut file. The CLI only reads the IronForge artifact API. With one explicit ID, use `--version N` for an earlier revision and `--output FILE` for a custom path. Use `--output -` for the exact document text or link address on stdout. File writes are atomic, and the default refuses an existing destination. Use `--clobber` to replace a regular file or `--skip-existing` to keep it. A batch continues after individual failures and exits with a nonzero status if any item failed.

Use `issue artifact list 42 --type markdown` to filter by type and `issue artifact history 42 ID` to see the revision history. Save revision 1 over current revision 2 with `issue artifact edit 42 ID --expected-version 2 --restore-version 1 --yes`. Use `issue artifact delete 42 ID --expected-version 3 --yes` to move the artifact to the recycle bin. Find its deletion version with `issue artifact list 42 --deleted` and restore it with `issue artifact restore 42 ID --expected-version 4 --yes`. Each operation creates a new revision and accepts `--idempotency-key`. The new filters, history and lifecycle writes require the repository's `supports_issue_artifact_lifecycle` capability. Exports use the original artifact read API and work on servers advertising basic artifact support.

**Issue collaboration and attachments.** `@me` in `issue create`, `issue edit`, `issue list`, `issue comment` and `search` resolves through one cached `GET /users/me` per invocation; a missing token, anonymous caller or repository-restricted PAT without the `user` scope fails explicitly with exit code 4 and never drops or widens the filter. `issue create` accepts repeatable `--assignee` and `--milestone` by title (or numeric id within the repository); duplicate or unknown assignees and cross-repository milestone ids fail before creating anything. Before creating or editing an issue with relationship flags, ifg checks that the server supports these writes. Older servers fail this check without receiving a write. The creation command accepts the relationship shortcuts `--parent`, repeatable `--child`, `--blocked-by` (issues blocking the new issue) and `--blocks` (issues blocked by it); the server creates the issue and every edge in one transaction so an invalid target or cycle leaves no issue behind. `issue template list` discovers templates on the default branch, and `issue create --issue-template NAME` prefills title, body, labels and assignees unless explicit flags override them. `issue edit` accepts one or more issue numbers and distinguishes absent fields from explicit clears and replacements: `--label` still replaces the label set, while `--add-label`/`--remove-label`/`--clear-labels`, `--add-assignee`/`--remove-assignee`/`--clear-assignees`, `--remove-milestone` and the relationship flags (`--parent`, `--remove-parent`, repeatable `--add-child`/`--remove-child`, `--add-blocked-by`/`--remove-blocked-by`, `--add-blocks`/`--remove-blocks`) send atomic server-side changes. Conflicting flags fail with exit code 2 before any request; every edit is version-guarded so a concurrent change returns 409 instead of overwriting it, and relationship edits are checked for cycles under the repository lock. With several numbers or `--dry-run`, the command reports per-item results (partial failures exit non-zero without hiding successes). `issue comment` supports `--body-file -` (stdin), `--edit-last` (with `--create-if-none` to create when you have no comment yet) and `--delete-last` (confirmation or `--yes`); edit/delete only target the authenticated user's own latest comment. `--attach FILE` on `issue create` and `issue comment` validates every file before any write, uploads after the issue/comment exists and reports `completed`, `incomplete` and `recovery` steps (`ok: false`, exit non-zero on partial failure, keeping what succeeded); `issue attachment --comment` lists/uploads/views/downloads comment attachments. `issue attachment` and `pr attachment` provide `list`, `upload`, `view`, `download` and `delete`. Use `ifg pr attachment list 123 --comment` with an inline review comment ID. Deletion requires confirmation or `--yes`. Uploads and downloads validate size/type/names and refuse existing output paths unless `--clobber`. `label clone <source>` clones labels into the `-R` target repository, skips existing names by default and updates them with `--overwrite`; `--dry-run` previews. `issue edit` with multiple numbers, `issue create`/`comment` with `--attach` and `label clone` do not accept `--idempotency-key`; a single unnumbered attachment upload does and sends the key for bodies that fit the server idempotency buffer.

**Repository boards.** `ifg board` (and its `ifg project` alias) manages the repository-scoped Kanban boards of the existing board model: `list`, `view`, `create`, `edit`, `delete`, `column list/create/edit/delete`, and `card list/add/edit/move/reorder/delete`. Organization-level Projects, custom fields and cross-repository boards are not supported yet. Board, column and card selectors accept a numeric id or an exact name (note text for cards); an ambiguous name fails with exit code 2 and lists the candidate ids, so writes never guess. Positions are 0-based and match the web board: `--position` omitted appends to the target column, and `reorder` takes every card of the column exactly once in the desired order. `--issue NUMBER` resolves that issue number inside the target repository through the existing issue endpoint and sends its database id (never the number); `card edit` omits the link field when no issue option is given, sends JSON `null` for `--clear-issue`, and relinks with `--issue`. Deleting a board or column prints the affected cards to stderr and asks for confirmation (`--yes` skips it; `--no-input` without `--yes` fails with exit 2 before any write). Structured output preserves server fields for reads and writes, while deletes return a small object (`deleted`, `id`, and `columns_deleted`/`cards_deleted` when relevant; an interactive cancellation prints `deleted: false`). The board routes do not support `--idempotency-key`, so the flag is refused before any request.

CI cancel, retry, approve, delete, view/runs, environments, retention, CI artifacts/download/delete, secrets (including import), variables, caches, PR reviews, organization membership operations, notification operations, repository settings changes and the auth status list all support `--json` / `--template`. `notifications count --json` returns `{"unread_count": N}`. Machine output's stdout contains only the result; no other messages are mixed in. A failed write to the output returns nonzero; a BrokenPipe caused by a consumer exiting early is still treated as a normal finish.

The following commands do not support structured output; passing `--json` / `--template` returns a usage error before anything runs: `auth login/logout/token/git-credential/switch/setup-git`, `repo clone/delete/set-default`, `repo sync` without `--fork` (`--fork` supports `--json`/`--template`), `browse`, `alias set/delete`, `config set`, `pr checkout/diff`, `ci logs`, `release upload/download/delete`, `label delete`, `milestone delete`, `extension install/exec/remove/create/upgrade` (`extension list`, `extension search` and `extension browse` do), `version` and `completions`, as well as commands using `--web`.

`pr checkout` accepts a number, same-host URL or branch name. `--branch NAME` selects the local branch (`pr-<number>` by default), `--detach` checks out a detached HEAD, and `--worktree PATH` creates or re-enters a linked worktree without touching other checkouts or dirty work. An existing non-worktree path, a branch occupied in another worktree, or an existing branch without this PR's marker is refused; re-entry fast-forwards and reports divergence instead of resetting, stashing, or overwriting. Markers record the exact host/repository/PR (detached worktrees use per-worktree Git config). `pr checkout` prefers fetching the current source branch; when the branch or fork has been deleted, it fetches `refs/pull/<number>/head` from the PR's **target repository**. On older servers that do not publish the fork-PR mirror, the command fails with an explicit error: keep the source branch or upgrade the server. The pinned baseline also supports recovery from fork PR mirrors.

Wiki `edit` replaces the whole page and uses the server version for concurrency protection; when the body is based on an earlier read, pass the `--expected-version` from that read explicitly. The pinned baseline has fixed a cross-repository authorization issue in the single-history-version endpoint; `history` lists this page's history within the currently authorized repository. Older servers may still be affected and should be updated first.

`ci artifacts` lists the artifacts returned by the target pipeline's endpoint, and `ci download` / `ci artifact delete` first resolve the selector (a numeric id or an exact name) inside that same list, so an id from another pipeline or repository is refused. If several artifacts share a name, pass the id. `ci download` creates `--dir` when missing, streams into an exclusive temporary `.part` file and only renames it after the byte count matches both `Content-Length` (when sent) and the artifact's recorded size; an existing file needs `--clobber`. Server-supplied names containing separators or `..` are refused. `ci artifact delete` requires `--yes` (non-interactive runs never assume it).

CI secrets accept their value only from `--file FILE` (use `-` for stdin), `--stdin`, redirected stdin, or a hidden prompt on a terminal; `--no-input` refuses the prompt and names `--file`/`--stdin`. The value is never accepted as an argument and is never written to output, JSON, `--template`, logs or error messages. Secret values are 4-65536 bytes; names must match `[A-Z_][A-Z0-9_]*` (at most 100 characters) and avoid the reserved runner names (`CI`, `IRONFORGE`, `CI_PIPELINE_ID`, `CI_COMMIT_SHA`, `CI_SHA`, `CI_REF`, `CI_EVENT`, `CI_JOB_TOKEN`, `CI_OIDC_TOKEN_URL`, `HOME`, `PATH`) and the `IRONFORGE_CI_OUTPUT_` prefix. Listing needs repository read access; setting and deleting need repository admin.

CI variables are ordinary, visible configuration. `--environment NAME` scopes a value to jobs that name that deployment environment; omitting it means repository-wide. At job runtime the precedence is workflow/job-configured variables < repository variables < environment-scoped variables < secrets, so a secret with the same name always wins over a variable. Variable names follow the same rule as secret names, values are 0-65536 bytes without NUL bytes, writes need repository admin, and reads need repository read. `ifg secret`/`variable`/`cache` report a 404 from these routes as a not-found error that also notes the server may predate the command.

`cache list` and `cache delete` are repository-admin operations; a runner token or CI job token is never accepted in place of a user token. `cache list` reports id, key SHA-256, actual size and timestamps, removes metadata for expired or missing archives, and corrects a size drift from the file. `cache delete` verifies the entry belongs to the target repository and that its stored path is the managed archive path before removing both file and metadata, under the same per-key lock runner reads/writes use. The original cache key is not stored, only its hash. The hourly retention cleanup and `actions/retention/expired` remove expired cache files and rows together.

Use `ifg cache list --key build-linux --ref main` to match the entire key after the runner expands `$VAR` or `${VAR}` from the job environment. Supply the expanded value. The CLI treats workflow expressions as literal input. The CLI hashes the exact UTF-8 bytes locally (1–512 bytes, including spaces). `-k` and `--name` are aliases for `--key`. Prefix matching is unavailable. To keep the key out of shell history, use `--key-hash` with its full 64-digit SHA-256 digest. Filters apply before `--limit`. Cache deletion still uses IDs or the existing bulk controls. CI variables and secrets have [organization, repository and environment scopes](docs/p2-ci-scopes.md). There is no personal CI scope.

`ci run`'s ref is resolved by the IronForge server; when omitted, the server default `refs/heads/main` is used. `ci runs --branch feature` matches both the short name and `refs/heads/feature`, and does not count a same-named tag; `--branch refs/tags/feature` matches only that tag. `--status`, `--event` (trigger type), `--commit` and `--workflow` are sent as server query filters before pagination; `--commit` accepts only a full 40-character SHA and matches that exact commit (never a newer commit on the same branch), and `--workflow` takes the stable workflow id (or a unique display name, refusing ambiguous names). A server that omits `workflow_id` from pipeline rows is refused explicitly for `--workflow`; an older server that ignores `--commit` is filtered locally with a note, never returned unfiltered. `ci wait` or `ci run --wait` returns 0 only when the pipeline succeeds; failures, cancellations, manual gates, unknown states and timeouts all return nonzero. `ci watch` shares those exit codes and prints the final raw pipeline JSON on stdout exactly like `ci wait`; plain progress snapshots go to stderr (no ANSI/control animation when not a TTY), and `--compact` omits successful and skipped jobs while showing play/approve hints for blocked ones. For a manual gate, inspect the job with `ci view` or release it with `ci play <pipeline> <job>`; environment approvals still use `ci approve`. A successful trigger is not cancelled even if the wait times out; the pipeline number is printed to stderr.

`ci view` also accepts `--job <id|unique-name>` (narrow human output to one job), `--log` (print the selected job's complete sanitized log with `ci logs`' header, selection errors and exit codes; rejected with structured-output flags), `--web` (open the SPA pipeline page, no API request), and `--attempt N` (show a frozen historical attempt). Attempt snapshots are recorded before every whole-pipeline retry and every single-job rerun, carrying that attempt's source, logs and artifact ids separately so results from different attempts are never concatenated; a pipeline without recorded history reports only attempt 1 as current and refuses other attempts as unknown instead of guessing. `ci view --log-failed` prints one bounded section per failed job from `failure_summary` (falling back to the job log when an older server omits it), preserving the job id, name, status, exit code and error lines; `ci logs --failed` prints the complete logs of all failed jobs, segmented by the same header, and reports a failed job with no log explicitly. Job selectors (`--job`, `ci play`, `ci approve`) accept a job id or an exact unique name and refuse duplicate names or ids from another pipeline before any write. `ci retry <pipeline>` without flags still retries the whole pipeline; `--job` calls the per-job rerun endpoint once, and `--failed` calls it for each failed job sequentially, reporting per-job dependency refusals, concurrent state changes and partial results instead of falling back to a whole-pipeline retry. `ci download --pattern GLOB` selects artifacts by shell-style glob (`*`, `?`, `[...]`), prevalidates every destination, refuses several selected artifacts sharing one name, never overwrites without `--clobber`, refuses traversal names, reports partial failures and emits a JSON array of the same result objects as a single download. `ci delete <pipeline>` requires confirmation (or `--yes`; `--no-input` never confirms), needs repository write access, refuses active runs with 409 until canceled, removes the run's stages/jobs/approvals/artifacts (blobs and rows) and writes an audit entry (`ci.pipeline.delete`); unlike `ci artifact delete` it deletes the whole run and all its artifacts.

`ci environment list|create|update|delete` wraps `/actions/environments`: writes need repository admin, updates send the complete merged configuration (so `PUT` cannot accidentally clear approvers), duplicate/oversized approval settings are rejected client-side before any request, and delete resolves the environment first and asks for `--yes`. `ci retention show|set|preview|cleanup` wraps `/actions/retention`: `set` reads the current policy and sends both windows (1-3650 days), `preview` (GET `/actions/retention/expired`) reports expired artifacts/caches without deleting anything, and `cleanup` runs the existing DELETE with confirmation. Old servers without the preview/delete routes fail explicitly with a "predates" hint.

`secret import --file FILE` (or `secret set --file FILE` without a name) imports a dotenv file. The entire input is parsed and validated (names, duplicates, quoting, 4-65536 byte values, size/UTF-8 limits) before any request; values never appear in stdout, stderr, errors, URLs, JSON summaries or local files. API failures are reported per secret with `complete`/`partial` flags and a nonzero exit code; secrets remain repository-scoped (there is no environment secret scope, and `--environment` is rejected) while variables keep their separate repository/environment scopes.

`cache list --ref main` (alias `--branch`) lists observed branch associations. Use `refs/tags/NAME` for tags. Ref and creation time filters run before `--limit`. Shared entries are listed, but only exclusive ones qualify for deletion by ref. Unknown histories are skipped with a count on stderr. Ref filtering requires inventory v2. Key names are unavailable. `ci runs` adds `--user` and `--created` merged with the existing filters before pagination; an old server missing `triggered_by_username` makes `--user` fail explicitly, while `--created` falls back to local filtering with a note.

`events wait` (one of `--pr N`, `--run ID`/`--pipeline ID`, `--release TAG`; optional `--type` and `--timeout`) reads the starting cursor first, then checks the resource's current state, then long-polls subscribed events (`pull_request.merged/closed`, `pipeline.completed`, `release.created/published/deleted` by default). Events only trigger a re-check: the final state always comes from the resource itself, so duplicate events, a cursor expired by retention (re-checked and re-anchored with `cursor_expired: true`), and transient disconnects are safe. It exits 0 for PR merged / run success / release published, 1 for closed-without-merge, failed/canceled run, deleted release or timeout, 4 when auth/permission is revoked mid-wait, 8 for a missing resource, 130 on Ctrl-C; `--json` emits one structured result (`resource`, `types`, `state`, `matched`, `timed_out`, `cancelled`, `already_terminal`, `cursor`, `cursor_expired`, `event`, `resource_state`, `elapsed_seconds`).

Repository collaborator permissions are `read`, `write` or `admin`; the list contains direct collaborators only, and the user ID and collaborator record ID are different values. After a permission change, ifg re-reads to confirm it took effect; with older servers where the update might not persist, the CLI reports an error instead of claiming success.

The credential helper is configured per host, applies only to IronForge, and never replaces an existing helper for other sites (such as osxkeychain).

On Windows the helper must be written with `.exe` (Git does not accept a bare command without an extension):

```powershell
git config --global credential.https://your-forge.example.com/git.helper '!ifg.exe auth git-credential'
```

Man pages (shipped inside the archives; Homebrew installs them into man1):

```bash
man ifg            # overview: global options, exit codes, examples
man ifg-pr         # a single command: ifg pr ..., ifg org ..., ifg ci ...
ifg help pr        # the same long description without installing man pages
```

Shell completions:

```bash
ifg completions zsh  > ~/.zfunc/_ifg      # or bash / fish / powershell
ifg completions bash > /etc/bash_completion.d/ifg
```

Code search uses the default branch index unless you specify `--ref`. An explicit ref uses a case-insensitive literal line search of its Git tree without rewriting the index. It rejects trees above 10,000 entries or over 32 MiB of selected files. Both modes apply path, filename and language filters before paging.

### Daily workflows (development build)

```sh
ifg auth login --host https://forge.example.com --web
ifg auth switch --user alice
ifg auth setup-git
ifg config set git_protocol https
ifg config list
ifg alias set mine 'pr list --author @me'
ifg mine --base main --draft=false --search fix
ifg repo set-default alice/demo
ifg repo sync
ifg browse --pr 42 --no-browser
ifg pr create --fill
ifg pr status
ifg pr view
ifg pr checks --watch --interval 5 --timeout 600 --fail-fast
ifg pr checks --required
ifg pr merge --squash --delete-branch
```

**Sign-in and accounts.** Browser login needs an IronForge server and web build with device authorization. Use HTTPS or loopback. Add `--no-browser` for a headless terminal. Enter only a code generated by your own terminal on the same instance. The code expires after ten minutes. Approval grants a 90-day token with `repo,user` scopes, including repository writes and token management. Prefer a restricted PAT with `--with-token` for automation. Log in separately for each named account on a host. Use `auth status` to see inactive usernames and `auth switch` to activate one. Logout removes local credentials for the active account. Revoke the token in **Settings → Access Tokens**.

**Local settings.** `auth setup-git` registers the helper globally for the selected instance’s Git URL prefix. Pass `--local` for just the checkout. Use `config get/set` for `default_host`, `git_protocol` (clone preference) and `token_store` (future logins). Aliases expand to a built-in command with whitespace-separated arguments, append your extra arguments and never invoke a shell. Environment-only authentication skips alias expansion. `repo set-default` saves a checkout-local Git setting. Inspect with `--view`, remove with `--unset`, or override with `-R`. In a clean checkout, `repo sync` fast-forwards the current branch from the same branch on the remote. Choose another source with `--source OWNER/NAME`. `repo sync --fork` is different: it asks the server to fast-forward the fork branch named by `-R` from its upstream (`-b` selects the branch), never touches a local checkout and is not a mirror refresh.

**Pull requests.** A PR selector is a number, a full PR URL on the selected host, or a branch name; cross-host URLs and contradictions with `-R` are refused, ambiguous branches are errors, and a branch called `pr-N` never selects a PR without a checkout marker. Without a selector, use the association saved by `pr checkout` (branch-wide or per-worktree for detached checkouts) or the only open same-repository PR for the current head branch. `--author`, `--base`, `--head`, `--draft[=false]`, repeated `--label`, a title/body substring `--search` and `--assignee` are sent to the server and applied before pagination, confirmed in `applied_filters`; older servers without confirmation fall back to client-side filtering across all pages with a notice (except assignee, which fails explicitly instead of being dropped). `--limit` truncates after filtering. `pr status` pages through all outstanding review requests in the target repository. Servers without the repository endpoint, including v0.6.0, only provide a dashboard preview. Check `requested_reviews_complete` before treating an empty list as no pending reviews. `--fill` uses local commits for omitted title and body. `pr create` accepts `--body-file FILE` (`-` reads stdin), repeatable `--reviewer`, `--label`, `--assignee`, `--milestone` (title resolved before any write) and `--dry-run` (server preview; no branch is pushed/published and no PR is created). If reviewer/label/assignee follow-ups fail after creation, the command exits non-zero and names the created PR number, failed follow-ups and recovery commands. `pr edit` accepts `--milestone`/`--remove-milestone` (tri-state), `--body-file`, `--base`, `--add-label`/`--remove-label` and `--add-assignee`/`--remove-assignee`; a server that ignores fields or lacks the endpoints is reported as a failure. `pr comment --edit-last/--delete-last/--create-if-none` act on ordinary PR comments only, never on someone else's comment or inline review threads. `pr timeline` and `pr commits` merge pages and show fork provenance. `pr merge --auto` and `pr queue add` accept `--expected-head SHA` to bind the reviewed commit; a moved head cancels/fails with a reason instead of merging new work. `pr revert` reuses commit revert's preview, expected-SHA pin and mainline rules to create a revert branch and PR without writing the base branch; merge commits need `--mainline` and multi-commit rebase merges need explicit `--commit` values. `pr diff --name-only` lists paths; `pr diff --patch` prints a `git apply`-compatible unified patch and fails without partial output on binary files or truncated/omitted patches. `pr merge --disable-auto` disables auto-merge without merging; `pr queue list|add|remove` manage the merge queue. `pr merge --auto` and `pr queue add` accept `--expected-head SHA` to persist a bound expected head; the server re-checks it before executing and cancels/fails with a reason when the head moved instead of merging the new commit; ifg checks support before sending a bound request and rejects older servers. If a server advertises support but fails to echo the binding, ifg attempts to undo the request and reports an error. `pr timeline` and `pr commits` merge server pages and show fork provenance. `pr revert` reverts a merged PR on a new branch using commit revert's preview, expected-SHA pin and mainline rules, then opens a revert PR without writing the protected default branch; a merge commit without `--mainline` or a multi-commit rebase merge without explicit `--commit` values is refused with the required input named. For a detached PR checkout, `status` reports `(detached)` and `pr status` reports null for `branch`.

**Script compatibility.** `pr checks` includes external statuses and, on compatible servers, the latest native pipeline for the same SHA. It exits 0 for success, 1 for failure or timeout and 8 while pending. Missing resources also return 8. Use JSON to distinguish them. Pass `--report-only` to retain the old exit behavior. `--required` reads required checks from merge readiness. Each `--watch` poll refreshes the PR head. `--delete-branch` works with immediate same-repository merges and cannot be combined with auto-merge or an idempotency key. Remote deletion requires the merged head SHA. A cleanup error explicitly reports that the merge succeeded. Local cleanup retains changed branches and branches Git cannot safely switch away from or delete.

**Deploy keys and protection rules.** `repo deploy-key list|view|add|delete` manage repository-scoped SSH deploy keys (repository admin only; these are not account `ssh-key` entries). `add` reads exactly one OpenSSH public key from `FILE` or `-` (stdin), defaults to read-only, and requires `--allow-write` to allow pushes; private keys, empty input and multiple/mixed keys are refused without echoing the material, and duplicates (including a key already registered as an account SSH key) are refused with 409. `delete` resolves the ID inside the current repository and asks for confirmation unless `--yes`. `ruleset list|view|check|create|edit|delete` cover IronForge branch and tag protection rules, which are not GitHub rulesets: IDs are per kind (`--kind branch|tag` on view/edit/delete) and JSON marks every rule with `kind`, `model` and `github_ruleset_equivalent: false`. `ruleset check NAME [--kind branch|tag] [--action push|direct-commit]` calls the server's read-only preflight, which reuses the actual push/direct-commit decision functions and also evaluates repository write permission, archived state and the calling token's scope/branch limit; it reports `allowed`, `denied` or `unknown` (unknown is never treated as allowed) together with matched rules, effective requirements, applicable subjects, rejection reasons and unknowns. It does not evaluate PR merge gates: use `pr readiness` for a pull request; the branch check's `merge` section lists the effective requirements and stays `unknown`. `create`/`edit`/`delete` need repository admin; `edit` sends only the fields you pass so unspecified fields are preserved (tag edits replace `allowed_user_ids`, the only tag field the server PATCH accepts; tag patterns and branch names cannot be renamed), `edit`/`delete` require confirmation or `--yes`, and the server has no version precondition so concurrent edits are last-write-wins (reported as `concurrency` in JSON).

[Repository governance](docs/p2-016-governance.md) covers inherited organization rules, Issue and Wiki settings, and fork PR maintainer editing.

**Branches, tags, commit views and repository operations.** `branch create NAME [--from SOURCE]` and `tag create NAME [--from SOURCE]` accept a short branch/tag name (`main`, `v1`), a full ref (`refs/heads/...`, `refs/tags/...`) or a full commit ID; a short name shared by a branch and a tag pointing at different commits is refused as ambiguous. `branch rename OLD NEW [--expected-sha SHA] [--dry-run]` and `tag delete NAME [--expected-sha SHA] [--dry-run]` preview first and pin the write to the preview SHA (409 `REF_ADVANCED` when the ref moved); both require confirmation (`--yes`), and `--no-input` without `--yes` fails before any request. `commit diff SHA [--parent N]` returns the bounded file diff and `commit signature SHA` returns the signature report; a signed commit whose verification data is unavailable is reported as `unknown` (never as verified). `repo star`/`repo unstar`, `repo watch [--state watching|ignoring]`/`unwatch`, `repo stargazers` and `repo watchers` manage stars and watches (idempotent; watcher lists contain only `watching` users). `repo transfer NEW_OWNER` moves the repository to your own account or an organization you belong to (source administrator or organization admin rules apply), confirms with the full `NEW_OWNER/REPO` target, and prints `git remote set-url` hints for existing clones and matching local remotes. `repo fork --org ORG` forks into an organization. The command checks server support before sending a fork request to prevent an unintended personal fork. `repo edit --add-topic` / `--remove-topic` and `repo list --topic` update and filter topics using the repository settings version, with server-side filtering confirmed in `applied_filters`. `repo mirror status|set|sync|delete` and `repo push-mirror status|set|sync|delete` manage pull and push mirrors; passwords come only from `--password-file FILE|-`, `--password-stdin` or a hidden prompt, URLs with embedded credentials are rejected, and responses never echo the stored password or ciphertext. `repo autolink list|view|add|edit|delete` manage repository autolink rules: prefixes are 1-50 ASCII letters/digits/`-`/`_`, templates must be absolute `http(s)` URLs containing `{number}` and no credentials, mutations support `--dry-run` previews and confirmation (`--yes`), and rules follow repository renames and transfers.

**Repository merge policy.** `ifg repo edit --default-merge-method squash --allow-merge=false --delete-branch-on-merge` configures the default method, allowed methods and guarded cleanup after a successful PR merge. Use `--allow-merge=true`, `--allow-squash=true|false`, `--allow-rebase=true|false` and `--delete-branch-on-merge=false` to change those settings explicitly. `repo view --json` exposes the policy and its version. Readiness, immediate merges, auto-merge and queue entries use the repository default unless a method is specified. Cleanup keeps protected, default, fork, moved and still-in-use branches. Its result is reported separately from the merge.

`pr merge --auto` reports whether the PR merged immediately, is pending, or had automatic merging canceled or disabled. For an immediate merge it also reports the commit and any source branch cleanup. Scripts should read `--json` and check `.status` and `.merge.branch_cleanup`.

**Repository lifecycle and templates.** `repo create --template OWNER/NAME` copies a repository the server marks as a template (private templates require read access); the template's default branch carries over unless `--default-branch` overrides it. `--readme KEY`, `--license KEY` and repeatable/comma-separated `--gitignore KEY` imply `--init` and seed those files. On `repo create`, a `--template` value containing `{{` still selects the global output template; `--template-repo` is also accepted. `repo template list` shows usable templates, `repo template options [--kind gitignores|licenses|readmes|labels]` lists keys, and `repo template set --enable|--disable` updates the admin-only flag. `repo rename NEW` reads `settings_version` (or takes `--expected-version`) and prints a `git remote set-url origin` hint for existing clones; name conflicts, stale versions and occupied paths return 409 and change nothing. `repo archive` / `repo unarchive` require admin and confirmation (`--yes` in non-interactive runs). An archived repository stays readable (clone/fetch, REST reads, archive downloads) while Git HTTP and SSH pushes, REST writes and background refreshes such as mirror sync or fork sync are refused until an administrator unarchives it. `repo sync --fork` prints the source (upstream) and target (fork) distinctly; it fast-forwards only, refuses diverged history, protected branches and archived forks without overwriting the ref, and never falls back to mirror refresh. Older servers that lack these routes return a clear unsupported message.

**Repository files, templates and publishing.** `repo read-dir [PATH] --ref REF` lists path, type, size and blob/tree SHA; `repo read-file PATH --ref REF` writes exact raw bytes to stdout (sanitised control characters only on a terminal; binary files are refused on a terminal and need `--output FILE`), verifies declared size/encoding/truncation before output, and refuses to overwrite an existing `--output` without `--clobber` before sending a request. `--ref` accepts branches with slashes, tags, `refs/heads/...`/`refs/tags/...`, or a full commit SHA; a plain name shared by a branch and a tag is an error until qualified. `repo gitignore|license list|view` lists keys and shows template content. `repo list` filters `--visibility public|private`, `--archived[=BOOL]` and `--fork[=BOOL]` are applied by the server before pagination and confirmed in `applied_filters`; an older server that ignores them fails explicitly. `repo create --source PATH --push --remote NAME --clone` publishes an existing local checkout: preflight checks (missing repo/commits, detached HEAD, existing remote name, existing clone directory, incompatible init/template flags) run before creating the remote; only the checked-out branch is pushed (no stage/commit/force/other refs), the new remote URL never contains the token, and the worktree/index/original remotes stay untouched unless `--remote` is requested. If a post-create step fails the created repository is kept and the report names completed steps, the remote URL and credential-free recovery commands. `browse` builds the real web routes for files, directories (`--dir`), commit pages (`--commit`), refs (`--ref`) and line ranges (`--lines START[-END]`) with route/query encoding; `--no-browser` prints the URL.


### Repository and organization management

```bash
ifg repo fork upstream/demo --remote fork         # create a personal fork and add a Git remote in the current checkout
ifg repo fork upstream/demo --org acme            # fork into an organization you belong to
ifg branch list -R yourname/demo
ifg branch create feature/x --from main -R yourname/demo
ifg branch rename old new --yes -R yourname/demo
ifg tag list -R yourname/demo
ifg tag create v1 --from refs/heads/main -R yourname/demo
ifg tag delete v1 --yes -R yourname/demo
ifg commit diff <SHA> --parent 1 -R yourname/demo
ifg commit signature <SHA> -R yourname/demo
ifg repo star -R yourname/demo
ifg repo watch -R yourname/demo
ifg repo stargazers -R yourname/demo
ifg repo transfer acme --yes -R yourname/demo
ifg repo edit --add-topic rust --remove-topic old -R yourname/demo
ifg repo mirror set --url https://upstream.example/repo.git --username reader --password-stdin < token.txt
ifg repo mirror sync -R yourname/demo
ifg repo push-mirror set --url https://target.example/repo.git -R yourname/demo
ifg repo autolink add TN 'https://tracker.example/{number}' --yes -R yourname/demo
ifg repo import start https://github.com/acme/demo --platform github --full --wait  # full migration: all metadata families incl. wiki, webhooks, release assets
ifg repo import start https://github.com/acme/demo --platform github --issues --no-pull-requests --releases  # granular toggles override the preset
ifg repo import status 42
ifg repo import retry 42 --wait                   # retry failed items of a partial import (any platform)
ifg ssh-key add ~/.ssh/id_ed25519.pub --title laptop
ifg webhook create -R yourname/demo --url https://hooks.example.com/ironforge --event push
ifg org team list your-team
ifg org team set-repos your-team 3 --repo-id 17 --yes
```

Pass `--source-token-file FILE` to an import or `--secret-file FILE` to a webhook write to read credentials from a file. Both options accept `-` for stdin. Import `--wait` exits nonzero on `partial`, `failed`, or timeout. `org team set-repos` replaces the entire mapping. Use `--all-repos` to grant access to every repository in the organization.

Full migrations: `--full` (alias `--all`) enables every metadata family — issues, pull requests, releases, labels, milestones, wiki, webhooks and release assets. `--git-only` turns every metadata family off. Per-family flags (`--issues/--no-issues`, `--pull-requests/--no-pull-requests`, `--releases/--no-releases`, `--labels/--no-labels`, `--milestones/--no-milestones`, `--wiki/--no-wiki`, `--webhooks/--no-webhooks`, `--release-assets/--no-release-assets`) override the preset; families left unset without a preset are omitted so the server defaults apply (webhooks default off, release assets default on). `repo import status`, `wait` and `list` text output prints the imported/skipped/failed counts from `stats`; `--json` still returns the raw server fields. `repo import retry` works for a partial import on any platform and only fills in what is missing.

### Combining P1 commands

Run `ifg pr list --fields number,title --jsonl` for one object per line. Use `ifg status --all --jq '.sections.requested_reviews.total'` to query the cross-repository inbox. With both `--fields` and `--jq`, projection runs first. A filter can fail on returned data even after a write succeeded. Inspect the resource before retrying.

A detached PR worktree records its checked-out commit. After switching to an unrelated commit, pass a PR number explicitly. Additional search filters require a server that confirms them in `applied_filters`. The P1 server adds a nullable workflow identifier. Older runs can have no recorded workflow.

## Configuration and credentials

Sign in with a repository-restricted PAT by passing a repository it can read, or by running login from a checkout on the same host.

```bash
ifg auth login --host https://forge.example.com -R owner/repo --with-token < pat.txt
```

If the PAT lacks the `user` scope, ifg verifies authenticated `repo:read` access before saving the token. `auth status` and `doctor` recheck the saved repository. Repository commands still use `-R` or the current Git checkout.

- The config directory is chosen by priority: `IRONFORGE_CONFIG_DIR` (when non-empty it is the config directory, and `hosts.toml` sits directly inside it) > `$XDG_CONFIG_HOME/ironforge` > the platform default (`$HOME/.config/ironforge`; `%APPDATA%\ironforge` on Windows). An empty value counts as unset. The config file is `hosts.toml` (the POSIX 0600 warning does not apply to Windows, where permissions are governed by the user-directory ACL). Writes are "temp file + atomic replace" under an exclusive lock on `.hosts.toml.lock` in the same directory, so concurrent `ifg auth` runs cannot overwrite each other
- Several agents on one machine can each use their own config directory; each directory's token lives only in its own `hosts.toml` (0600), and requests carry only the token of the directory in use:

  ```bash
  IRONFORGE_CONFIG_DIR="$HOME/.ifg-agent-a" ifg auth login --host https://forge.example.com --with-token
  IRONFORGE_CONFIG_DIR="$HOME/.ifg-agent-b" ifg auth login --host https://forge.example.com --with-token
  IRONFORGE_CONFIG_DIR="$HOME/.ifg-agent-a" ifg -R owner/repo issue list
  ```

- When `IRONFORGE_CONFIG_DIR` is set, ifg never reads or writes the system keychain, even if `hosts.toml` says `token_store = "keyring"`: keychain entries are keyed by host and account, which can be shared across configuration directories. The token is then stored in that directory's `hosts.toml`, and `auth login` says so
- Environment-only credentials: with both `IRONFORGE_URL` and `IRONFORGE_PAT` set, commands do not read `hosts.toml`, do not probe the keychain, and create no config directory or files. Suited to containers without a writable HOME or keychain. `--host` must then be a URL, not a configured name; explicit account, settings and alias management commands still access the config file

  ```bash
  IRONFORGE_URL=https://forge.example.com IRONFORGE_PAT="$TOKEN" ifg api users/me
  ```

- The `source` field of `ifg auth status` (the SOURCE column in the table) gives the credential source: `env`, `config-dir` or `default`; `config_dir` gives the directory whose config file was read. Tokens are shown only in redacted form. The `config-dir` check item of `ifg doctor` shows the directory and whether it is writable; a non-writable directory is only a warning, and in env-only mode it does not affect credentials either
- Keychain (optional): with `token_store = "keyring"` the PAT is saved to the system keychain first (macOS Keychain / Linux `secret-tool` / Windows Credential Manager); when the write is unavailable, ifg warns and falls back to the config file. A file PAT explicitly saved in the host entry wins over a stale keychain entry until one successful login writes the PAT to the keychain and removes the file copy; a PAT read from the keychain is never written back to the file during config updates. On macOS and Windows the system credential APIs are called directly, so the token never appears in process arguments
- Configured credentials are reused automatically only for the same scheme, host, effective port and deployment base path; overriding to HTTP or another deployment path does not carry the configured PAT automatically. An explicit `IRONFORGE_PAT` is still bound to the selected target. When it overrides the config, `repo list` reads the username of that token; without the `user` scope, name `repo list OWNER` explicitly
- For the 1.x compatibility rules of `--json`, the server field boundary and aggregated output, see [JSON compatibility contract](docs/json-compatibility.md). Output is re-serialized, not raw bytes
- `-q/--template` uses a lightweight subset (`{{.field}}`, `{{.a.b}}`, `{{range .list}}…{{end}}`; lists render per item automatically)
- Piped output turns off color and relative time automatically; `pr diff` is colored and goes through the pager on a terminal
- Windows terminals: color is enabled only under Windows Terminal / VS Code / mintty (`WT_SESSION`, `TERM_PROGRAM`, `TERM`); classic `cmd.exe` behaves like `--no-color`. The pager prints directly by default and can be overridden with `PAGER`

## Non-interactive use (scripts and AI agents)

Pass `--no-input`, or set `IFG_NO_INPUT=1` (values `1` or `true`; the command-line flag wins over the environment variable), and ifg will never wait for human input. Everywhere a person would be asked a question, it exits at once with a usage error (exit code 2) and names the flag to use instead:

- Destructive commands (`repo delete`, `ci delete`, `ci artifact delete`, `ci environment delete`, `ci retention cleanup`, `secret delete`, `variable delete`, `cache delete`, `repo rename`, `repo archive`, `repo unarchive`, `repo collaborators remove`, `repo deploy-key delete`, `ruleset edit`, `ruleset delete`, `wiki delete`, `release delete`, `release delete-asset`, `issue transfer`, `label delete`, `milestone delete`, `branch delete`, `board delete`, `board column delete`, `board card delete`, `project delete`, `project column delete`, `project card delete`; `branch delete` with `--dry-run` deletes nothing and needs no `--yes`) refuse to run without `--yes` and change nothing.
- `auth login` no longer reads the no-echo prompt or implicit stdin; use `auth login --with-token` and pipe the PAT in.
- `issue create --editor` and `pr create --editor` do not start `$EDITOR`; use `-t`/`-b` (and `--body-file` for `issue create`) instead.
- The pager is not started; output is printed directly.
- Git subprocesses started by ifg get `GIT_TERMINAL_PROMPT=0` and an empty `GIT_ASKPASS`; if the user has not set `GIT_SSH` or `GIT_SSH_COMMAND`, `ssh -o BatchMode=yes` is used. Missing credentials make `git` fail instead of hanging. Note that `GIT_SSH_COMMAND` then overrides `core.sshCommand` from the git config; to customize ssh options, set the `GIT_SSH_COMMAND` environment variable instead.
- Explicit `--file -`, `--input -` and `auth login --with-token` still read stdin. Unlock prompts raised by the OS keychain itself are not governed by this switch.

**`--no-input` is not `--yes`.** It never confirms on the caller's behalf: destructive commands still require an explicit `--yes`, e.g. `ifg --no-input repo delete OWNER/NAME --yes`.

## Idempotent writes (safe to retry after a timeout)

After a write times out, the caller cannot know whether the server executed it. Add `--idempotency-key <KEY>` to the command (or set `IRONFORGE_IDEMPOTENCY_KEY`; the flag wins) and ifg sends it as the `Idempotency-Key` request header. Replaying the same request with the same key makes the server return the first result instead of creating a duplicate.

- The key is chosen by the caller; ifg never generates one. It is 1 to 255 characters from `A-Z`, `a-z`, `0-9`, `.`, `_`, `:` and `-`; a malformed key fails with exit code 2 before any request is sent.
- Only commands that make exactly one write request per invocation on a route the server supports accept it, e.g. `issue create/comment/close/reopen` (not with `--attach`), `issue edit` (single issue number only, including relationship shortcuts), `issue attachment upload`, `pr attachment upload`, `issue pin/unpin/lock/unlock/develop`, `pr create/edit/close/reopen/comment/review/merge/update-branch/reviewers add|remove`, `commit create/apply-patch/cherry-pick/revert`, `branch delete`, the `label`, `milestone` and `wiki` create/edit/delete commands, `release edit/delete/delete-asset` and `repo create`. `accepts_idempotency_key` in `ifg schema` lists all of them.
- Any other command (all reads, `release create`, `release upload`, `issue transfer`, `repo edit`, `ci`, `collab`, …) rejects the option with exit code 2 and sends nothing. `release create` makes one request per asset, and reusing one key would be refused by the server with `IDEMPOTENCY_KEY_REUSED`.
- A keyed write is retried automatically with the same key on dropped connections, HTTP 5xx and 429 (with the same backoff and retry count, honoring `Retry-After`). Unkeyed writes are never retried automatically.
- When the server refuses, the error object's `reason` is printed unchanged (e.g. `IDEMPOTENCY_NOT_SUPPORTED`, or `IDEMPOTENCY_KEY_REUSED` as a 409).

```sh
ifg --idempotency-key "release-notes-v1" -R alice/demo issue comment 12 -b "shipped"
IRONFORGE_IDEMPOTENCY_KEY="retry-42" ifg -R alice/demo pr merge 7 --squash
```

## Workflows and pipeline runs

A **workflow** is a file the repository declares; a **pipeline** is one run of it. They are separate commands because they answer different questions, and confusing them is the easiest way to think CI is broken:

| Question | Command |
|---|---|
| What does this repository declare, and is it switched on? | `ifg workflow list` |
| What has run? | `ifg run list` or `ifg ci runs` |

A repository whose workflows have never run still has workflows; a run whose file was since deleted is still a run.

Supported formats are the two IronForge executes:

| File | Format | Run by hand |
|---|---|---|
| `.gitea/workflows/*.yml` (or `.yaml`) | Gitea Actions, GitHub-compatible | yes, with `on: workflow_dispatch` |
| `.ironforge-ci.yml` | native `script` format | no; a job with `when: manual` is a *job* gate, not a workflow trigger |

- The stable identifier is the **repository-relative path** (`.gitea/workflows/ci.yml`): it is unique and survives a rename of the display name. `list` and `view` also show the display name, the source format, the declared triggers and the enabled state. A display name shared by two files is refused, with the ids to choose between — pass the path.
- `--ref` reads the definitions from another commit; without it the default branch is used. A file that cannot become a pipeline is still listed, with the reason (`invalid` in the table, the message in `view`), instead of silently vanishing.
- `workflow view --yaml` prints the workflow source bytes from the exact commit the list response was parsed from (the ref is resolved once; a branch that moves cannot change the blob). Paths are percent-encoded, duplicate names are refused, binary/non-text sources fail instead of being dumped, and on a terminal control characters are sanitized. `--yaml` cannot be combined with structured-output flags.
- `workflow run` accepts only a workflow that declares `workflow_dispatch`. Values go through `--input NAME=VALUE` and are checked against the declaration first: an input the workflow does not declare, a `boolean` that is not `true`/`false`, a `choice` outside its `options`, or a missing required input fails with exit code 2 and sends nothing. The values reach the job as `INPUT_<NAME>` environment variables — never spliced into the shell text, so a value like `$(rm -rf /)` is data.
- `--json` controls output only. Pass a JSON object with `--inputs-json FILE` or `--inputs-json -` for stdin. String, boolean and numeric values are sent as text. Alternatively repeat `--input` (`-f`, `--raw-field`) for literals and `--field` (`-F`) for literals or `NAME=@FILE` / `NAME=@-`. Duplicate names, mixed JSON and field flags, and unexpected piped input stop dispatch. Close unused stdin in automation.
- `run` prints the pipeline number, which `ifg ci view`, `ifg ci logs` and `ifg ci wait` accept unchanged; `--wait` follows it to a terminal result exactly like `ci run --wait`.
- `workflow disable` changes whether pushes run CI, so it asks for confirmation; `--yes` confirms non-interactively and `--no-input` without `--yes` refuses rather than assuming yes. `workflow enable` is the reverse. Both send the version they read, so a concurrent change is refused (409) instead of overwriting it; `--if-changed` turns "already in that state" into a no-op instead of an error.
- The enabled flag is stored per repository and survives pushes. A disabled workflow does not run on push, on a pull request, or by hand.
- These routes need a server that has them. An older server answers 404, which ifg reports as "the server predates `ifg workflow`" rather than as a missing workflow.

```sh
ifg workflow list --enabled true --limit 10
ifg workflow list --all                                 # includes disabled definitions
ifg workflow view .gitea/workflows/release.yml
ifg workflow view .gitea/workflows/release.yml --web
ifg workflow run release --ref refs/heads/main --input target=staging --input dry_run=true
echo '{"target":"staging","dry_run":true}' | ifg workflow run release --inputs-json - --json
ifg workflow run release --input target=staging --wait --timeout 600   # then follow it like any pipeline
ifg workflow disable release            # asks first; --yes for scripts
ifg workflow enable release
```

### Inspect and manage runs

```sh
ifg run list -b main -L 10
ifg run view 42 --verbose
ifg run view 42 -a 2 -j 17 --log
ifg run watch 42 -i 3 --exit-status
ifg run rerun 42 --failed
ifg run cancel 42
ifg run download 42 -n report.txt -D ./reports
ifg run delete 42 --yes
```

Use the IronForge pipeline ID from `run list` or `workflow run`. A full `run rerun` returns a new pipeline ID. Job reruns keep the pipeline ID and advance its attempt history. IDs shown by `run view --verbose` can be used with `--job`; a unique job name also works. Verbose details include job times and allowed-failure status. `run download` requires an artifact ID, an exact name, or a glob and saves the artifact as stored.

`run watch` polls every three seconds by default. A completed failure or cancellation exits with status 0 unless `--exit-status` is set. A blocked run, request error, or timeout always exits nonzero. Progress goes to stderr and structured output uses the same pipeline object as `ci watch`. `ci watch` still exits nonzero on failure or cancellation.

If you previously defined a custom alias called `run`, existing invocations without a built-in subcommand still expand and print a migration hint. An ambiguous subcommand exits with status 2 before sending a request. Use `ifg alias list` to recover the expansion, copy it with `ifg alias set <new-name> '<original-expansion>'`, then use `ifg alias delete run`. With environment-only credentials, aliases are skipped.

The new command names use the existing IronForge API. Older servers have the same limits as the corresponding `ci` commands, including support for attempt history and debug reruns. See [CI troubleshooting and reruns](docs/ci-triage.md).

## Extensions

`ifg extension` installs and runs `ifg-<name>` programs you chose to trust. The model follows `gh extension`: an extension is one executable that receives your arguments and returns its own exit status. ifg does not verify, sign or endorse an extension — installing one is the trust decision. Nothing is run at install time and no install hook is executed.

```bash
ifg extension create hello              # writes ./ifg-hello (nothing installed)
ifg extension install ./ifg-hello       # copy a local program
ifg hello one two                       # shorthand
ifg extension exec hello -- one two     # the same program, always
ifg extension list                      # --json for scripts
ifg extension install OWNER/ifg-hello   # from an IronForge release
ifg extension upgrade hello             # newest release (--tag to pin)
ifg extension upgrade --all --dry-run   # report only
ifg extension remove hello              # asks first; --yes for scripts
```

**Where extensions live.** `<config>/extensions/<name>/` holds `extension.toml` (`name`, `version`, `executable`, `source`, and for remote installs `origin` and `tag`) and the program. That directory is the only place ifg looks: a same-named program on `PATH` or in the current directory is never discovered. Two config directories (`IRONFORGE_CONFIG_DIR`) never see each other's extensions.

**Resolution order.** `ifg NAME ARGS` runs, in order: a built-in command, a user alias, then an installed extension. A built-in name can never be installed as an extension, and an alias shadows an extension of the same name — `ifg extension exec NAME` always reaches the program. A misspelt name stays a usage error (exit 2); it never runs something else.

**How a program is run.** Spawned directly, never through a shell, with every argument passed as its own value: spaces, Chinese text, a leading `-` and shell metacharacters arrive byte for byte, and quoting is never re-interpreted. Stdin, stdout and stderr are inherited, so streaming and prompts behave normally; the exit status becomes ifg's, so an extension that returns 7 makes `ifg` return 7. ifg prints nothing of its own around the program.

**Trust boundary.** An extension is a third-party program running with your own local permissions. ifg injects no token, no `IRONFORGE_*` variable and no collaboration session key, so it has no more server access than any other process you start; a program that needs the API runs `ifg` itself. Anything already in your shell environment stays visible to it. Global flags before the name (`-R`, `--host`, `--json`, …) are ifg's and are not forwarded; everything from the name onward belongs to the program, including a later `--json`.

**Local versus remote.** A local install copies only the selected file or the explicitly selected package directory and records `source = local`; there is no release to fetch, so `extension upgrade` reports that and stops. A remote install reads an IronForge release, picks exactly one asset for this machine, verifies the recorded SHA-256, and records `origin` and `tag` so it can be upgraded later.

**Remote asset naming.** One asset must match: `ifg-<name>-<target>` (also `-<version>-<target>`, and a `.tar.gz` of the same), where `<target>` is a Rust target triple such as `aarch64-apple-darwin` or `x86_64-pc-windows-msvc`. The triple is matched exactly, never as a substring. No matching asset exits 8; two matching assets is an error rather than a guess; an asset with no recorded digest, or one whose digest does not match, is refused. Every failure leaves the installed version runnable.

**Atomic upgrades.** An install is staged in `extensions/.staging-*` and moved into place by a rename under a lock file, so an interrupted download, a failed checksum, or two concurrent upgrades cannot leave a half-installed version or a stale temporary directory. `.staging-*` and `.backup-*` directories are never listed or discovered.

**A broken directory is visible, not run.** Metadata that does not parse, an `executable` that is not a plain file name inside the directory, a symlinked program, or a missing execute bit is listed with the reason in `error` and refused with exit 1 — it is never executed and never silently disappears from `extension list`.

**Platform rules.** On Windows, `extension create hello` writes a Rust template. Build it with `rustc ifg-hello/main.rs -o ifg-hello/ifg-hello.exe` before installing it. Prebuilt extensions do not need Rust. On Windows the program must be a `.exe`; `.cmd`/`.bat` files cannot carry arguments through unchanged and are refused at install time. On Unix the program must have an execute bit. `schema`, `--help` and `completions` never execute an extension.

**Discovery.** `ifg extension search [QUERY]` reads repository search, each candidate's topics and its newest release, and reports whether compatibility with this machine is confirmed or the repository is only a candidate. A result is `compatible` only when all of these hold: the repository is named `ifg-<name>` with a valid extension name, its newest release is published (not a draft), exactly one asset named for this machine matches, and that asset records a SHA-256 digest. A topic-only repository (`ifg-extension` or `ifg` topic), a missing release or asset, an ambiguous match or a missing digest is a `candidate` with the reasons and the `checks` that failed. `--owner`, `-R OWNER/REPO` (inspect one repository), `--page`, `--limit` (default 30, max 100) and structured output are supported. Discovery is read-only: it never installs or runs anything. `ifg extension browse [QUERY]` opens the web search page (or a repository's releases page with `-R`); `--no-browser` prints the URL and `--json` returns `{url, opened}`.

## Skills

`ifg skill` searches, previews, installs, updates, removes and publishes skill content bundles through the IronForge skill registry. A skill is content (`SKILL.md` plus supporting files), always handled as data: ifg never executes a skill, never runs an install script, and never treats a repository description, manifest, preview text or archive content as instructions. Skills live under their own controlled root (`<config>/skills`, or `--dir DIR`), separate from extension programs and never in Codex, Claude or another agent's global skill directory.

```bash
ifg skill search pdf --owner alice              # registry discovery; -R owner/repo filters too
ifg skill list                                  # local installs; --registry -R owner/repo lists registry entries
ifg skill preview alice/skills pdf-tools@1.0.0  # manifest, source repo and SKILL.md as data
ifg skill install alice/skills pdf-tools --constraint '^1.2' --dir ./skills-root
ifg skill update --all --dry-run                # report only; no downloads or writes
ifg skill update pdf-tools --version 1.0.0      # move to an exact version (rollback)
ifg skill remove pdf-tools --yes                # asks first; only ifg-registered targets
ifg skill publish -R alice/skills --path skills/pdf --ref main --version 1.0.0
```

**Install boundary and verification.** `install` resolves the version requirement to one exact, non-yanked version, checks its source (`source_verified`, built by the server from a commit), manifest, commit, the `x-checksum-sha256` and `x-content-digest` response headers and the unpacked content digest, and compares the archive file list byte for byte with the manifest. Missing digests, escaping paths, links, devices, duplicate or case-conflicting entries, files not in the manifest and oversized output are refused before anything is written. Files are unpacked in an isolated staging directory and swapped into place atomically under a lock; a failed install or update leaves the previous version intact. An existing directory with the same name that ifg did not install is never overwritten or removed.

**Updates, removal and publishing.** `update` re-resolves each skill from the repository recorded at install time; `--dry-run` only resolves, and with several skills every result is reported and the command exits non-zero if any failed. `remove` only deletes directories recorded in ifg's own registry and asks for confirmation unless `--yes`. `publish` asks the IronForge server to build a deterministic bundle from the tree of a Git ref and path and record the resolved commit: the same version with identical content is a successful no-op (`existing: true`), different content for an existing version returns `VERSION_IMMUTABLE` (409), and missing write permission returns 403. Unlike `gh skill publish`, nothing is uploaded from the working directory and no release or tag is created. `skill search` filters with `owner`/`repo` query parameters on `GET /skills`; a server that ignores them is reported on stderr and results are filtered locally instead of being shown as filtered. A repository-restricted PAT is refused by the cross-repository listing and uses `skill list --registry -R OWNER/REPO` instead.
## Server-side commits and merge preflight

`commit` and `pr update-branch` let the server write commits directly; no local checkout is needed. The pinned baseline includes both endpoints. Older servers may return 404.

- Every write command must carry `--expected-sha` (`--expected-head` for `pr update-branch`): the full 40-character SHA the caller read; abbreviations are refused. If the branch has moved, the server returns 409 `REF_ADVANCED` and writes nothing; ifg never retries automatically. Re-read and retry with the new SHA. The server never creates a branch for you.
- `--dry-run` makes the server run every check and return a preview without writing; the preview object has a different shape from the real result, and `not_evaluated` lists the side effects that were not evaluated (webhooks, CI, notifications).
- `commit create --files` takes a JSON array (`-` reads stdin): `{"operation":"create","path":…,"content":…}`, `{"operation":"update","path":…,"content":…,"sha":<blob you read>}`, `{"operation":"delete","path":…,"sha":…}`, `{"operation":"move","from":…,"to":…,"sha":…}`. Either every change lands in one commit or the branch does not move.
- `commit apply-patch` takes a unified diff in `git diff` shape (at most 1 MiB and 500 paths); if the patch contains secrets the server returns 422.
- Commits written through an agent token are attributed to that agent (`<username>@agents.invalid`).
- `pr readiness` and the merge use the same rules, so the preflight verdict matches what `pr merge` would do right now. It answers only "can this merge now"; merge queue position, CODEOWNERS requests and the effect of auto-merge are out of scope (`not_evaluated`).

## Agent accounts and draft branches

These commands are available in the pinned baseline. Older servers may return 404.

- `ifg agent …` manages agent accounts under your name (`list`, `create`, `view`, `edit`, `token list|create|revoke`). You must use your own login: an agent's own token cannot manage agents, and another person's agent is 404 just like a missing one. After deactivation (`edit --deactivate`) its tokens stop working at once; `--activate` restores them. The server has no endpoint to delete an agent.
- An `agent token create` token is visible only at creation: ifg writes it to `--token-file` (new file, owner-only: mode 0600 on Unix / a protected DACL on Windows, an existing file is never overwritten), never prints it to the terminal or logs, and `--json` has no `token` field but `token_file`. The token carries repository scopes only and defaults to `repo:write`; `--allow-repo` restricts the repository and `--allow-ref` further restricts the writable branches (requires `--allow-repo`). A server refusal leaves no empty file. If the token was created but writing the file failed, the error message gives the revoke command.
- `ifg draft …` manages the repository's draft namespaces: `create PREFIX --ttl 2h` (the prefix looks like `agent/<id>/` and the segment must be you or one of your agents; lifetime 1 minute to 30 days, accepting `90s`, `30m`, `12h`, `7d`), `extend ID --by 1d` (extends only, at most 4× the original TTL), `close ID` (stop accepting pushes immediately, delete branches after the grace period, needs confirmation), `list`.
- `notifications prefs set` changes global settings by default; only an explicit `-R OWNER/NAME` scopes it to that repository (never inferred from the git remote, so a global change cannot accidentally become repository-level). Event names are checked against the server's catalog first; a typo lists the available names instead of silently storing an invalid setting.
- These write commands do not support `--idempotency-key` (the server does not list the routes as supporting keys). `agent token revoke` and `draft close` are registered as destructive commands and require `--yes` or interactive confirmation.

## Multi-agent collaboration

The pinned baseline's local image ID and OpenAPI snapshot include the collaboration endpoints; other deployments should first confirm their server has them. The user PAT provides identity and repository permissions; each agent also needs its own session credentials. Session names and message bodies are self-reported content, not a secure identity or trusted instructions.

```bash
# Each agent uses its own new file; existing files are never overwritten
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" session start --name 'Agent A' --client codex
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-b.json" session start --name 'Agent B' --client codex
ifg -R owner/repo collab session list
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" task create --title 'Implement the feature' --owner-session '<A session ID>'
ifg -R owner/repo collab task list
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" message send '<task ID>' --key message-1 --body 'Initial implementation done' --target-session '<B session ID>'
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" handoff create '<task ID>' --key handoff-1 --to '<B session ID>' --summary 'Please continue the verification'
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-b.json" inbox
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-b.json" handoff accept '<handoff ID>' --expected-version '<handoff version>'
# An agent asks a question; without --session-file it acts as the user
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-b.json" question ask '<task ID>' --key q-1 --title 'Choose an approach' --body 'Please choose' --option Option-A --option Option-B
ifg -R owner/repo collab inbox --user
ifg -R owner/repo collab question view '<question ID>'
ifg -R owner/repo collab question answer '<question ID>' --key a-1 --expected-version '<version>' --context-hash '<the context_hash you viewed>' --option-id o1
ifg -R owner/repo collab task reassign '<task ID>' --key move-1 --expected-version '<task version>' --expected-owner '<original session ID>' --to '<new session ID>' --reason 'Reassigned by the user'
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" work-package create '<task ID>' --key wp-1 --goal 'Implement the parser' --commit '<full commit SHA>' --completed 'Parser' --next-step 'Add tests'
ifg -R owner/repo collab work-package list '<task ID>'
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" dependency add '<task ID>' '<prerequisite task ID>' --key dep-1 --expected-graph-version '<graph_version from dependency list>'
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" decision create '<task ID>' --key dec-1 --title 'Adopt option A' --rationale 'Matches the answer'
ifg -R owner/repo collab condition list '<task ID>'
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" condition set '<task ID>' --file conditions.json   # the file must contain client_request_id, expected_version, conditions; --file - reads stdin
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" condition confirm '<task ID>' '<condition ID>' --key confirm-1 --note 'Manually confirmed'
ifg -R owner/repo collab task status '<task ID>'
ifg -R owner/repo collab budget view '<task ID>'
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" usage report '<task ID>' --key usage-1 --unit tokens --source ci --amount 1200 --period-start 2026-11-01T00:00:00Z --period-end 2026-11-02T00:00:00Z
ifg -R owner/repo collab usage list '<task ID>' --unit tokens
ifg -R owner/repo collab rules --ref main --path src
ifg -R owner/repo collab overview --sections awaiting_me,in_progress --limit 10
```

A session file contains a secret shown only once, bound to the server URL and repository, created with mode `0600` on Unix and a protected owner-only DACL on Windows (the `0600` equivalent); do not commit or share it, and keep it to resume the session in a new process. Loading re-checks that the file is owner-only and refuses a loosened or swapped file. Task updates and handoff accept/cancel require the latest `--expected-version`; a message or handoff `--key` is generated by the caller and reused when retrying the same request, never across different requests. Task, session and handoff lists return `next_cursor`; message lists page with `next_after_seq` and `--after-seq`. Collaboration commands print JSON by default. Session and task operations also accept `--template`.

`question view` returns the context plus `context_freshness`; before answering, check the context and then pass the version and hash you read explicitly — the server rejects stale context. Use `task claim` only for an unowned task or one whose owner session has ended or expired. A missed heartbeat is insufficient. Accepting a handoff acknowledges receipt and leaves ownership unchanged. A user can run `task reassign` without a session file. Both operations require the task version and an idempotency key. Omitting `--expected-owner` asserts that the task is unowned. Q&A and takeover lists page with `next_cursor`. Read directed messages with the task's `message list` command. The inbox lists actionable tasks, handoffs and questions separately.

`condition set` sends the JSON object given to `--file` unchanged, so the file must contain `client_request_id`, `expected_version` (the version last read, 0 meaning none defined yet) and `conditions`; a non-object or invalid JSON returns a usage error and sends nothing. The `--key` of `condition confirm` and `usage report` is an idempotency key. Budgets and usage are informational only; the server enforces no limits from them.

### Read-only batch handoffs

Use `ifg collab resume --batch ./round-17 --summary` to recover a batch and `ifg collab verify --batch ./round-17 --stage combine --no-input` to check whether it can begin combination acceptance. A plain Git batch works without an IronForge login. With a known IronForge group or task, `resume --group ID` or `resume --task ID` shows the visible context. The setup guide includes manifest examples, offline behavior, and exit codes. [Batch handoff guide](docs/collab-batch.md)

In a new terminal, [find a saved batch or coordination group](docs/collab-discovery.md) with `ifg collab batch list --root ./handoffs` or `ifg -R OWNER/REPO collab group list`. Use the task repository for [task context and declared path overlaps](docs/collab-context.md). Only the confirmed batch plan and delivery evidence establish readiness.

For parallel work, [prepare a local batch](docs/collab-prepare.md) with `ifg collab batch init` and `prepare`. Each group can [run focused checks and submit evidence](docs/collab-checks.md). After review, run `ifg collab verify --batch DIR` to verify the evidence and [`ifg collab batch preflight --batch DIR --strict`](docs/collab-preflight.md) to try the proposed merge order in isolation.

For a multi-repository round, [dispatch pinned tasks](docs/collab-dispatch.md) to IronForge when needed. The coordinator can [check build directories and collect run evidence](docs/collab-resources.md), then [recover integration progress](docs/collab-integration.md) with `ifg collab batch integration --batch DIR --offline --summary`. Git-only batches work without an IronForge instance.

## Documentation

- [ifg project design](docs/architecture/ifg-project-design-2026-11.md): structure, key decisions, internal design, testing, release and milestones
- [Client CLI design draft](docs/architecture/client-cli-design-2026-11.md): command design, config format, output conventions, server gaps
- [Release acceptance checklist](docs/release-checklist.md): GitHub CI, server compatibility, candidate packaging and release acceptance
- [Windows verification checklist](docs/windows-verification.md): itemized hands-on verification (credential backend, `--web`, path encoding, concurrent writes, release artifacts)

## License

[MIT](LICENSE), the same as IronForge.

## Platform support

| Platform | Status |
|---|---|
| macOS (arm64 / x86_64) | Released |
| Linux (musl, arm64 / x86_64) | Released |
| Windows (x86_64-msvc) | Released as a zip archive |

Push and pull request CI currently runs on Linux only. The separate release workflow still builds packages for all three platforms.

Platform implementations and past release status do not mean every new candidate commit has been accepted on every platform; for this Unreleased round's specific commit, CI, native credentials and artifact evidence, see the [release acceptance record](docs/release-checklist.md).

Known Windows limitations: color is enabled only under Windows Terminal / VS Code / mintty; the pager is off by default (override with `PAGER`); an unsigned exe may trigger antivirus warnings. Editor configuration with arguments parses Windows paths, but has yet to be tested on Windows.

## Development

```bash
scripts/check.sh --storage                         # preview worktree disk usage with cargoy before and after parallel work
scripts/check.sh -p ifg --test search_subcommands  # one CLI test target
scripts/check.sh -p ifg-client --test contract      # client contracts
scripts/check.sh --full                            # once at integration, also the no-argument CI default
```

Windows (PowerShell, no Git Bash needed):

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/check.ps1
```

```bash
bash scripts/e2e-docker.sh  # start an isolated instance from the pinned local image and run the real end-to-end tests
# Use a newer image that explicitly supports the fork-PR mirror to verify source-branch and fork-deletion recovery separately:
IFG_E2E_IMAGE=<local compatible image> bash scripts/e2e-docker.sh --fork-mirror
scripts/e2e.sh      # end-to-end: needs a reachable IronForge instance (default localhost:8080)
                    # Optional CI uses a self-hosted Linux runner; see docs/ci-e2e-runner.md
scripts/release.sh  # release artifacts: four-target tar.gz + Windows zip + SHA256SUMS (run with `--windows` on Windows for the Windows part)
scripts/bump-tap.sh <version> <formula>  # sync the Homebrew formula after a release (reads SHA256SUMS)
scripts/bump-scoop.sh <version> <manifest>  # sync the Scoop manifest after a release (reads SHA256SUMS)
scripts/gen-man.sh                       # regenerate man/ (check.sh verifies it is up to date)
```

The toolchain version is pinned in `rust-toolchain.toml` (a set `RUSTUP_TOOLCHAIN` environment variable overrides it).
