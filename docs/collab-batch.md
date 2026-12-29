# Read-only collaboration handoffs

Run these commands from any directory. The batch directory is explicit. A plain Git batch uses local Git and its trusted remotes without an IronForge login.

```bash
ifg collab resume --batch ./round-17 --summary --no-input
ifg collab verify --batch ./round-17 --stage handoff --item A1 --no-input
ifg collab verify --batch ./round-17 --stage combine --json --no-input
ifg collab resume -R acme/forge --group GROUP_ID --summary
ifg collab resume -R acme/forge --task TASK_ID --json --no-input
```

`combine` is the default stage. Repeat `--item` to verify a subset and its applicable prerequisites. A ready handoff means the requested delivery can be received. A ready combination report means the requested scope can begin combination acceptance. Use `--offline` when Git remotes and IronForge must remain unqueried. Verification requires locally available evidence for any facts used offline.

`resume` returns 0 after producing a report, including when investigation is still needed. `verify` returns 0 only for a complete, ready scope and returns 1 with the report otherwise. When a request cannot produce a report, stdout is empty and the exit code distinguishes usage (2), authentication or permission (4), an unknown entry or item (8), and other execution failures (1). JSON is the default and errors end with the usual JSON object on stderr. `--summary` switches to text. `--json` and `--summary` are mutually exclusive. Filters, streaming output, and templates are unavailable.

## Prepare a batch directory

Keep the records outside the working trees. The coordinator maintains `batch.json`, private machine bindings in `local.json`, and candidate selections and evidence acknowledgements in `review.json`. Each contributor supplies one `deliveries/<item>/<attempt>.json` per attempt. The read-only `resume` and `verify` commands consume these files. To create them, [prepare a batch](collab-prepare.md), then [submit and review the evidence](collab-checks.md). After verification, [preflight](collab-preflight.md) checks the proposed combination separately.

This example is a minimal `batch.json`. Replace `base_oid` with the full dispatch starting commit of your repository. Use a canonical path for a local bare remote such as `/srv/git/cli.git`; an ordinary network Git repository uses an identity such as `github.com/acme/cli`.

```json
{
  "schema": "ifg.collab.batch/1",
  "batch_id": "round-17",
  "revision": 1,
  "title": "CLI handoff",
  "repos": [{
    "id": "cli", "kind": "git", "identity": "/srv/git/cli.git",
    "target_ref": "refs/heads/main",
    "base_oid": "1111111111111111111111111111111111111111"
  }],
  "checks": [{
    "id": "parser", "kind": "test", "accepts": ["local_review"],
    "expected": {"selection": "parser"}
  }],
  "items": [{
    "id": "A1", "group": "A", "repo": "cli", "title": "Parser change",
    "branch": "feature/parser", "required": true, "delivery": "remote",
    "required_checks": ["parser"]
  }]
}
```

Bind the repository and any item checkout on this machine using `local.json`. These are absolute paths. `remote` is the name of an existing remote in the trusted checkout. Its URL or canonical local destination must match the manifest identity. Private Git remotes can use an existing SSH agent or configured HTTPS request headers. A private HTTPS remote that relies exclusively on a credential helper may appear as unknown during read-only observation.

```json
{
  "schema": "ifg.collab.local/1",
  "batch_id": "round-17",
  "repos": {"cli": {"root": "/work/cli", "remote": "origin"}},
  "worktrees": {"A1": "/work/cli-parser"}
}
```

- For `delivery: "local"`, bind the item worktree. For `delivery: "remote"`, the selected candidate must match the remote branch. Set `require_local_clean: true` on a repository to also require clean local observations for its remote deliveries.
- A `ifg.collab.delivery/1` record identifies `batch_id`, `revision`, `item_id`, `attempt_id`, and the full `candidate_oid`. Its `evidence` entries specify `id`, `check_id`, `subject` (at least `repo` and full `oid`), `source`, `observed_at` (RFC 3339), `outcome` and `details`. A test records its `selection`, `worktree`, counts `passed`, `failed`, `skipped`, and `exit_code`. Use `agent_report` for a contributor's test result.
- A `ifg.collab.review/1` record specifies `batch_id`, `revision`, `selections` and `acknowledgements`. Each selection identifies `item_id`, `attempt_id`, `candidate_oid` and `delivery_digest` (`sha256:` followed by the SHA-256 of the exact delivery bytes). Each acknowledgement identifies `item_id`, `attempt_id`, `delivery_digest`, `check_id`, `evidence_id`, `decision`, `reviewer`, `reviewed_at` and `basis`. A coordinator who verifies the result can record `decision: "accepted"`. Rerun checks affected by changes to the candidate or required inputs.
- An item may declare `dependencies` entries such as `{"item":"A1","at":"combine","requires":"handoff"}`. Increase the revision and record `previous_revision` and `change_note` when the scope or policy changes.

A passing test record needs a clean worktree, a zero exit code, no failures and at least one executed test. List required names in `expected.required_cases` and successful names in `details.covered_cases`. The number of distinct names cannot exceed `passed`. List each skipped case once in `details.skipped_cases` and allow it explicitly in `expected.optional_cases`. A skipped case cannot also count as covered. For the same candidate and selection, use `supersedes` to link a reviewed retry to the earlier evidence ID. The retry must cover the original named cases and at least as many executed tests. Documentation and build checks do not require test counts, but reported failures, nonzero exit codes or a dirty worktree prevent readiness.

To observe IronForge tasks in a batch, use `kind: "ironforge"`, a positive numeric `repo_id`, and an `identity` in the form `host[:port]/owner/repo`. Include the base prefix in the identity for a deployment at a subpath, for example `forge.example/team/owner/repo`. Bind each such item with its `task_id`. Select the instance through `--host`, `IRONFORGE_URL`, or existing ifg settings. The manifest identifies repositories and cannot choose a network destination. Use `-R` only for `--group` or `--task` discovery.

With a known group or task only, `resume` reads visible context on a server with the collaboration API. For a group, it follows visible link pages. For a task, it reads its declared owner and status, completion conditions, dependencies, and work-package pages. The batch size stays unknown and `verify` requires a manifest. With `--offline`, discovery reports the requested ID and the unavailable context without resolving the host.

If you only know the local records root or the IronForge anchor repository, see [collaboration discovery](collab-discovery.md) to list candidate batch directories or group IDs.

## 中文说明

批次目录使用明确指定的 `--batch DIR`。主控维护上方示例里的 `batch.json` 和本机 `local.json`，执行组按尝试写入 `deliveries/<item>/<attempt>.json`，主控核对完整提交和记录摘要后在 `review.json` 选定候选并认可证据。普通 Git 批次直接读取本机与绑定的远端，支持实际裸仓的规范化绝对路径，无需登录 IronForge。私有远端可用已有的 SSH agent 或 HTTPS 请求头。仅通过 Git credential helper 认证的私有 HTTPS 远端可能显示为未知。已接入 IronForge 的批次还需仓库 `repo_id` 与交付项 `task_id`。子路径部署把前缀写入 `identity`，用 `--host`、`IRONFORGE_URL` 或现有配置指定实例。

`resume --summary` 展示待处理项、责任方和可继续的交付。`verify --stage handoff --item A1` 核对单项收件及其依赖。默认 `combine` 阶段判断指定范围能否开始组合验收。`--offline` 跳过 Git 远端和 IronForge 请求。`-R OWNER/NAME` 只用于已知组或任务的发现模式。发现报告只计本次可见对象，预期数为未知。两条命令只读，无需会话文件。报告默认输出一个 JSON 对象。`resume` 出具报告即返回 0。`verify` 的报告未满足当前阶段时返回 1，报告仍写 stdout。参数和输入格式错误、认证失败、入口或交付项不存在分别返回 2、4、8，诊断写 stderr。

测试记录中的已通过用例数应覆盖具名的成功用例，跳过的用例需逐项列出并在策略中明确允许。复验需用 `supersedes` 关联旧证据，覆盖原有用例名和执行数量。文档和构建检查无需提供测试数量，但明确失败、非零退出码或脏工作树会阻止通过。
