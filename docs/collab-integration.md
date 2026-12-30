# 协作批次集成状态

`ifg collab batch integration` 从已选交付、组合候选、验证记录和远端观察恢复集成进度。报告给出最早缺证据的必需阶段、原因和仍可独立推进的工作。默认输出一个 JSON，使用 `--summary` 可读简报。查询生成报告后退出 0，`--strict` 在任何必需阶段未完成时退出 1。

```sh
ifg collab verify --batch "$batch" --stage combine
ifg collab batch preflight --batch "$batch" --strict
ifg collab batch integration --batch "$batch" --offline --summary
```

默认只访问本机。显式 `--github` 使用已配置的 `gh` 向 GitHub 读 PR、目标引用和所需 CI。显式 `--ironforge` 读取 `IRONFORGE_URL` 选定的实例，沿用 ifg 本机凭据，核对仓库远端身份和 IronForge 仓库 ID。`--offline` 与两个在线选项互斥。保存的远端观察在离线报告中标为历史事实，完成判定需要实时读取。

## 固定候选和验证记录

```sh
ifg collab batch integration --batch "$batch" --record-candidate "cli=$candidate_oid"
ifg collab batch integration --batch "$batch" --record-run "$full_run_id"
ifg collab batch integration --batch "$batch" --record-pr "cli=$pr_number" --github --require-ci
```

候选使用完整提交 OID。若第一个分支可快进，也支持用 `git merge --no-ff` 保留合并提交，此时仍逐步核对实际父提交及额外改动。命令核对实际目标、P0 已选交付、预检顺序、候选的父提交与文件树。同分支多项交付必须使用同一头。同一头已经包含时跳过重复的合并步骤。可用 `--candidate-target OID` 固定预期目标。手工解决冲突或补充提交时，提供全部实际变更的 `--extra-path PATH` 与一条 `--extra-reason TEXT`。工作树或分支推进时，报告指出受影响的候选和运行。

`--record-run` 读取 `p1/integration-runs/<run-id>/result.json`，校验 B4 封存摘要及当前批次、提交、文件树。报告可以展示人工、未完成及定向运行。完整门禁由对应仓库的受控 `full` 记录证明。纯客户端、仅 Markdown 变更的候选可用 ifg 的受控 `docs` 记录。跨仓阶段要求匹配基线所选场景的受控 `e2e` 记录。

## 声明仓库角色和跨仓验证

用 `batch init` 生成显式角色和契约。例如为服务端使用 `backend` 别名，为客户端使用 `tool` 别名。

```sh
ifg --no-input collab batch init --preset dual-repo --id round-42 \
  --out "$spec" --record-root "$records" --worktree-root "$trees" \
  --repo-alias srv=backend --repo-alias cli=tool \
  --repo-root "backend=$server_checkout" --repo-root "tool=$client_checkout"
ifg collab batch prepare --spec "$spec" --batch "$records/round-42" --summary
```

默认双仓示例要求服务端完整门禁、基线更新、组合 E2E 和客户端完整门禁。主控确认本轮无跨仓契约变化且无需组合 E2E 时，可用 `--contract-unchanged` 生成两个跨仓门禁均无需执行的计划。各仓仍需独立完整门禁。单仓使用 `--preset single-repo` 和 `cli` 绑定，或使用 `--preset server-only` 和 `srv` 绑定。两者同样可用 `--repo-alias` 指定别名。

`batch init --import FILE` 保留清单中每个仓库的角色、验证配置和契约。下面是 `repos` 里的两条条目示意，实际清单还需填写 `kind`、`identity`、`target_ref` 和 `base_oid` 等字段。

```json
[
  {"id": "backend", "role": "server", "validation_profile": "ironforge"},
  {
    "id": "tool",
    "role": "client",
    "validation_profile": "ifg",
    "contract": {"server": "backend", "baseline": true, "combined_e2e": true}
  }
]
```

- `role` 决定服务端或客户端阶段。活动服务端排在客户端之前。改别名时同步更新清单、绑定和契约中的仓库 ID。
- `validation_profile` 选择现有 B4 受控验证配置 `ironforge` 或 `ifg`。收录的记录必须匹配仓库、候选和配置。
- 双方均有活动交付时，每个客户端都需要把 `contract.server` 指向对应的活动服务端，并分别声明是否要求更新基线和组合 E2E。只要求组合 E2E 时，仍需采集真实合并对应的认证镜像证据以核对运行，但无需单独的基线更新阶段。

`init`、`prepare`、`resume` 和 `integration` 都显示 `integration_scope`。准备摘要包含角色、验证配置、映射和门禁要求，确认的计划摘要绑定清单中的声明。新候选同时绑定决定其阶段的范围摘要，跨修订保留原有记录。

没有声明的旧清单从已知仓库标识或旧别名推断角色。无已知识别信息的活动单仓沿用客户端默认值。能识别出一对服务端和客户端时，沿用双仓的完整跨仓门禁，并显示推断依据。多仓关系缺失、冲突或含糊时，工具要求主控明确角色、验证配置和契约，阻止准备应用、整批或跨仓组合确认和集成留证。交付项的核对与计数仍可独立查看。

## 合并中断和基线

```sh
ifg collab batch integration --batch "$batch" --github --record-observation backend --summary
ifg collab batch integration --batch "$batch" --github --ironforge \
  --record-baseline backend --baseline-client tool --baseline-container "$container_id" \
  --baseline-snapshot fixtures/openapi/openapi-v0.12.0.json \
  --batch-exemptions "$batch_exemptions_file" --e2e-selection collab-context
```

合并请求响应不明时，重新读取已绑定 PR，核对精确头、目标分支、实际合并提交和目标包含关系。目标分支继续推进时，报告保留已证实的历史合并。Squash 或 rebase 结果需要证明合并包含原目标，并与候选文件树一致，才可确认对应关系。运行记录继续绑定实际验证的提交。

默认 CI 可选并显示 `CI_NOT_QUERIED`。绑定 PR 时选用 `--require-ci`，表示要求当前 PR 头的所有已报告检查和提交状态均通过。检查缺失、未完成或来源不可读时，该阶段仍需核对。实际平台的分支保护规则由平台在合并时执行。

基线按清单里的契约映射绑定。一个服务端供多个客户端使用时，用 `--baseline-client` 选择目标。契约要求组合 E2E 时提供 `--e2e-selection`。基线要求受控 Docker 容器的完整 ID。将 `IRONFORGE_URL` 设为该容器在本机发布的回环地址，容器端口为 8080。采集核对运行容器、镜像 ID、准确的服务端合并 SHA 与干净标记，再认证读取 OpenAPI。版本化快照从客户端候选的 Git 树读取，比较操作、参数、响应和结构，并报告新增、删除或变更。与版本或身份不匹配的采集可保留为失败证据。重建服务端时重新采集基线并复验关联 E2E。

`--batch-exemptions` 读取主控提供的 JSON 字符串数组，如 `["GET /repos/{owner}/{name}/example"]`。没有临时豁免时传 `[]`。命令只判断该数组里的条目是否已覆盖或仍留在候选的 `fixtures/openapi/uncovered.txt`。文件修改与重新提交由主控完成。

## 同步和收尾

```sh
ifg collab batch integration --batch "$batch" --github --summary
ifg collab batch integration --batch "$batch" --github --record-run "$smoke_run_id" --post-sync
ifg collab batch integration --batch "$batch" --github --strict
```

同步检查分别显示各仓库的最新目标和本地目标 OID，并报告前进、落后、分叉及工作树修改。主控在干净工作树中同步，再绑定针对当前目标的受控冒烟运行。冒烟后仍可查看可选的资源盘点。

只有显式记录动作写入 `p1/integration/<manifest-digest>/state.json`。此前修订的状态保留在各自目录。记录使用批次写锁、原子发布和摘要校验，网络请求和 Git 核对在取得写锁前完成。预览和在线查询均只读取，临时试合并对象位于隔离目录。所有合并、同步、执行测试、修改豁免和资源回收由有授权的人员或现有专用命令执行。
