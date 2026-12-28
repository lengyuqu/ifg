# CI and automation commands

## Migrate scripts from gh

Add `--strict-gh` during migration to catch common argument mismatches before the command performs any work. The check reports a usage error with exit code 2 and leaves stdout empty. Use `--no-input` independently to turn off interactive prompts.

| gh syntax | ifg syntax |
| --- | --- |
| `gh issue list --json number -q '.[].number'` | `ifg --strict-gh issue list --jq '.[].number'` |
| `gh issue list --json number,title` | `ifg issue list --fields number,title` |
| `gh api repos/acme/demo/issues -f title=Example` | `ifg --strict-gh api repos/acme/demo/issues -X POST --raw-field title=Example` |
| `gh issue list -S 'is:closed'` | `ifg --strict-gh issue list --query 'is:closed'` |
| `gh pr list -S 'is:merged'` | `ifg --strict-gh pr list --query 'is:merged'` |

Use `--json` alone for all available fields. Use `-q '{{.number}}'` for a template and `--jq .number` for a jq expression. The CLI suggests `--fields` for already-invalid gh-style field selections even without strict mode.

With API fields, select `-X GET` for query parameters and `-X POST` when creating an object. `-f`, `--raw-field` and `--field` take string values. `-F` and `--typed-field` handle typed values, including the role of gh's `--field`. Existing commands still default to GET when strict mode is off.

`-S/--search` is a literal title or body search. Strict mode flags recognizable qualifier tokens for Issue and PR lists. To match those tokens literally, omit `--strict-gh`. `--query` requires an IronForge server that acknowledges advanced list queries. See the supported filters in [advanced query and workbench filters](p1-query-filters.md).

`ifg schema api` describes the global `--strict-gh` switch and lists the `--raw-field` alias for `--field`. Commands and existing script output keep their usual formats.

## Exit status and artifact identity

`ifg ci view 42 --exit-status` prints the requested output and exits 1 for a failed, canceled, error, manual or approval-blocked run. Successful, skipped, running or pending results exit 0. Use `ci wait` when a script must wait for completion. Without the new flag the original status behavior is unchanged.

Use `--attempt N` for the specific snapshot and `--job ID_OR_NAME` for its job status. The JSON document remains the full snapshot. A missing or ambiguous job is an error. `--web` cannot report a status.

```sh
ifg ci view 42 --attempt 2 --job test --json --exit-status
ifg ci download 42 --name 123 --dir ./out
```

A positional artifact selector resolves an ID before a name. `--name` always matches one literal name, even for a numeric name. Use only one of the positional selector, `--name` or `--pattern`. For duplicate names use the numeric artifact ID.

## Diagnostic retries

`ifg ci retry 42 --debug` requests runner diagnostics for the new attempt. Use `--job ID_OR_NAME` or `--failed` to select jobs. A whole-pipeline retry returns a new run ID. Job reruns stay under the existing run ID and advance its attempt history. Jobs reopened because of dependencies use the same mode. Wait for the current attempt to stop before changing the mode of a per-job rerun.

Use `ifg ci logs ID --job NAME` to read the `[ifg-debug]` lines for an executed job. They include the runner type, execution backend, elapsed time, timeout limit, and exit or timeout result. The diagnostics contain fixed fields. Shell commands and environment values are never traced. Regular script output still goes through Secret and job credential masking.

The CLI requires the server's `retry_debug_v1` capability before sending a diagnostic retry. On external-runner installations, a diagnostic job stays queued until a compatible runner polls. Upgrade the external runner to execute it. Normal job dispatch remains available to older runners.

To run the live command suite, build ifg and point it at an isolated loopback IronForge instance with the full `IFG_E2E_BUILD_COMMIT`. Set `IFG_E2E_DEBUG_RUNNER` to `embedded`, `external` or `legacy` to match the test instance.

```sh
cargo build --locked -p ifg
CARGO_BIN_EXE_ifg="$PWD/target/debug/ifg" \
  cargo test --locked -p ifg-e2e --test p1_cli_automation -- --ignored --nocapture --test-threads=1
```

## Cache and label lists

```sh
ifg cache list --ref main --last-accessed '>=2026-12-01' --min-size 4096 --sort size_in_bytes --order desc --limit 10
ifg label list --search fix --sort name --order asc --limit 20 --json
```

Byte bounds are inclusive. Last-access filters use the same date syntax as `--created`. Cache sort keys are `created_at`, `last_accessed_at` and `size_in_bytes`. Explicit sorting defaults to descending, or last access when only the order is given. Labels match a case-insensitive substring of the name or description. They sort by name or creation time (`created`), ascending by default. With no explicit sort or order, lists keep server ordering. Filtering and sorting precede truncation. Ties use the ascending ID. Unknown response fields are retained in structured output.

## Browser shortcuts

Use `ifg browse --settings`, `--wiki` or `--actions` to open repository settings, the wiki or pipelines. Add `--no-browser` to print the destination. `ifg browse --file src/main.rs --ref main --blame` opens the file attribution view. It cannot be combined with line highlighting.

## Import CI variables

`ifg variable set --env-file vars.env` reads a dotenv file. Use `--env-file -` for stdin. Existing environment and organization scope options apply to the full batch. Do not supply a positional name or value in this mode. Variables are plain configuration and can be read back through the API. Store sensitive values as Secrets.

The parser accepts blank lines, comments, optional `export` and quoted values using the same syntax as Secret imports. Variable values may be shorter than four bytes. Invalid syntax, duplicate names or reserved names abort the batch before any write. A server error leaves earlier successful writes intact and returns a nonzero exit status. With `--json`, inspect `succeeded`, `failed`, `complete` and `partial`. The summary omits values. Retry only failed names with the same scope.

## Import command aliases

Import one UTF-8 YAML or JSON mapping of alias names to command strings. Use a path or pass `-` to read stdin. Flat YAML from `gh` and the complete JSON object from `ifg alias list --json` use the same shape.

```yaml
bugs: issue list --label bug
my-prs: pr list
```

```sh
ifg --no-input alias import aliases.yml
ifg alias list --json > aliases.json
ifg --no-input alias import - --clobber < aliases.json
```

Every expansion begins with a built-in ifg command and uses the same whitespace splitting as `alias set`. Import stores the definitions for later invocation. Shell aliases (starting with `!`) are rejected, and placeholders and shell expressions in command arguments stay literal. Duplicate entries, invalid names and built-in command conflicts abort the entire import. Existing alias names require explicit `--clobber`. `--json` reports the imported and replaced counts.
