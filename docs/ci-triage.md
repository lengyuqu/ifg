# ifg CI 排障与重跑（P1 B 组手册）

状态：确认（本分支代码与测试）｜适用范围：`ifg 0.11.x` + 本组 IronForge 服务端改动

## 失败定位

- `ifg ci runs --commit <40位SHA>`：精确提交过滤（绝不匹配同分支新提交）；`--workflow <稳定标识>`（仓库相对路径，或唯一显示名，重名拒绝）与 `--event <触发类型>`、`--status`、`--branch` 均作为服务端查询参数在分页前执行。服务端为 `workflow_dispatch` 记录所选工作流，单文件 push（原生 `.ironforge-ci.yml` 或唯一匹配的 `.gitea/workflows/*.yml`）也会记录；多个 Gitea 工作流合并的 push 流水线无法归因到单个工作流，`workflow_id` 为 `null`。旧服务端缺少 `workflow_id` 时 `--workflow` 明确报错；忽略 `--commit` 的旧服务端由客户端本地过滤并在 stderr 提示。
- `ifg ci view <id> --log-failed`：优先用服务端 `failure_summary`（缺失时按同一规则从日志生成），对每个失败 job 分段给出 ID、名称、状态、退出码、错误行与日志尾部；无日志明确显示 `no log recorded`。`--json` 仍输出原始流水线详情（含 `failure_summary` 与 `log`）。
- `ifg ci logs <id> --failed`：按相同头部输出每个失败 job 的完整日志；无失败 job 或某失败 job 无日志均明确说明；日志中的所有控制字符经 `output::sanitize` 清除，秘密值由服务端在落盘时掩码。

## 重跑与人工作业

- `ifg ci retry <id>`：保持整条流水线重试。
- `ifg ci retry <id> --job <ID|唯一名称>`：只调用单作业 rerun 接口；重名、跨流水线 ID、审批门禁或成功 job 均在写入前拒绝。
- `ifg ci retry <id> --failed`：只对失败 job 逐个调用 rerun 接口；依次报告 `dependency`（前序 stage 阻塞）、`state_changed`（并发状态变化）、部分成功等结果，绝不退化为整条重跑。`--json` 汇总对象字段见 JSON 兼容文档。
- `ifg ci play <id> <job>`：只调用 play 接口启动人工作业；`waiting_approval` 作业拒绝并提示 `ifg ci approve`。`ci approve` 仍只调用 approve 接口。

## 跟随与下载

- `ifg ci watch <id> [--compact] [--timeout N]`：退出码与 `ci wait` 相同；stdout 只输出终态原始流水线 JSON（`--template` 同 `ci wait`），进度快照写 stderr，纯文本无 ANSI/回车。`--compact` 省略 success/skipped，显示失败/运行中/阻塞 job，并为 `manual`/`waiting_approval` 输出 `ci play`/`ci approve` 提示。
- `ifg ci download <id> --pattern '<GLOB>'`: 支持 `*`、`?`、`[a-z]`、`[!a-z]`。写入前校验所有文件名并拒绝 `..`/分隔符，拒绝选中多个同名制品，预检目标已存在（需 `--clobber`），逐件流式落盘，部分失败返回非零并列出失败制品，不遗留 `.part`。

## 验证

- ifg：`bash scripts/gen-man.sh && bash scripts/check.sh`；定向：`cargo test -p ifg --test ci_triage --test ci_artifacts --test cli --test ci_trigger --test workflow --test schema --test structured_commands`。
- IronForge：`python3 scripts/check-docs.py`、`bash scripts/check.sh --full`；定向：`cargo test -p rg-http --test ci_triage_tests`、`cargo test -p rg-ci --test ci_triage_workflow`、`cargo test -p rg-db --lib m20261222_000001_add_pipeline_workflow_id`。
- 隔离容器 E2E：用本组干净提交构建临时镜像后 `IFG_E2E_IMAGE=<临时镜像> bash scripts/e2e-docker.sh --ci-triage`；不挂宿主 Docker socket，不改变共享基线镜像 ID 与 OpenAPI 快照。
