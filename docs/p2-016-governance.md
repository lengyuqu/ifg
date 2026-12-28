# Repository governance

```sh
ifg ruleset create --org acme --pattern 'release/*' --require-pr --require-approval --required-approvals 2
ifg ruleset list --org acme
ifg -R acme/widget ruleset list --parents
ifg -R acme/widget ruleset view 1 --parent
ifg -R acme/widget ruleset effective release/next --json
ifg -R acme/widget repo edit --enable-issues=false --enable-wiki=false
ifg -R acme/widget repo edit --enable-issues --enable-wiki
```

Organization administrators manage their branch protection rules with `--org`. Repository rules and inherited rules have separate IDs. Existing `list` and `view --kind` calls retain their repository scope. `list --parents` identifies the source of each rule. Effective output reports the matching rules, approval count, required checks and push exemptions. An empty exemption list allows nobody to bypass, and a null list means the rules impose no bypass requirement.

Issues and Wiki start enabled. Disabling a feature hides its content and rejects feature requests. Re-enabling restores the existing content. The CLI reads the settings versions before writing and reports a conflict if the settings change concurrently. A server without the settings or inherited rules reports that an upgrade is required.

For a fork PR, a source fork administrator can grant or revoke permission from the PR's base repository context.

```sh
ifg -R acme/widget pr edit 42 --allow-maintainer-edit
ifg -R acme/widget pr update-branch 42 --rebase --maintainer-edit --expected-head "$reviewed_head"
ifg -R acme/widget pr edit 42 --allow-maintainer-edit=false
```

The grant starts disabled. It permits an upstream writer to rebase this PR's non-default source branch onto the base tip using the pinned head and base commits. Use `--dry-run` to preview. The source branch still follows its protection rules and credential restrictions. Ordinary Git pushing continues to require a direct source repository write grant. The regular `--rebase` workflow still requires write access to both repositories. Older servers fail before a grant change or delegated rebase is sent.
