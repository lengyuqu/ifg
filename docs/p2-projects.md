# P2 A 组 · 跨仓项目（`ifg projects` / IronForge `/projects`）

See [Project associations, templates and recovery](p2-project-lifecycle.md) for project links, draft-aware copies and the recycle bin.

本文描述个人项目。v0.14.0 新增的组织项目、规划与草稿见[组织项目](p2-org-projects.md)。

状态：已实现（ifg 0.13.0 + IronForge 0.8.0）｜可信度：确认｜来源：`crates/ifg/src/cmd/projects.rs`、`crates/ifg-client/src/projects.rs`、IronForge `docs/design/projects.md`、`crates/rg-http/src/api/projects.rs`

## 是什么

个人拥有、默认私有的跨仓项目：把同一 IronForge 实例内多个仓库的 Issue / PR 收进一个项目，用内建状态 `todo`、`in_progress`、`done` 做项目内流转。项目用个人命名空间或 `--org` 选择，仓库看板用 `-R` 选择。

- 关联身份：`project_id + object_type + object_id`（数据库稳定 ID，不是仓库名或 Issue/PR 编号）。仓库改名、转移、删除、原路径重用都不会把旧条目挂到别的仓库上。
- 状态只存在项目内，不回写 Issue / PR。
- `ifg project`（单数）是仓库看板命令 `ifg board` 的兼容别名。脚本可用 `ifg board edit -R OWNER/REPO --board-by id ID` 或 `--board-by name NAME` 显式选择看板。个人项目用 `ifg projects edit id:ID`，组织项目再加 `--org ORG`。选择数字名时可用 `name:NAME`。

## Issue 转移

支持安全转移的服务端会更新条目的当前源仓库、编号和版本，条目 ID、状态与备注保留。调用方失去目标仓库读取权限时，该项和相应计数会隐藏。项目关闭不阻断源对象转移。请在转移后重新读取条目版本。

## 命令

```
ifg projects list   [--state open|closed|all] [--page N] [--limit N] [--all]
ifg projects view   PROJECT
ifg projects create NAME [--description TEXT]
ifg projects edit   PROJECT [--name NAME] [--description TEXT | --clear-description] [--expected-version N]
ifg projects close  PROJECT [--expected-version N]
ifg projects reopen PROJECT [--expected-version N]

ifg projects item list   PROJECT [--status STATUS] [--type issue|pr] [--source-repo OWNER/REPO]
                                  [--page N] [--limit N] [--all]
ifg projects item add    PROJECT OWNER/REPO --type issue|pr --number N [--status STATUS] [--note TEXT]
ifg projects item edit   PROJECT ITEM [--status STATUS] [--note TEXT | --clear-note] [--expected-version N]
ifg projects item remove PROJECT ITEM [--expected-version N] [--yes]
```

选择器与语义：

- `PROJECT` 接受数字项目 ID 或本人项目的精确名称；名称重复时报 `usage` 并列出候选 id。只能看到/操作自己的项目。
- `ITEM` 是数字条目 ID（`ifg projects item list` 可查）。
- `--status` 接受 `todo`、`in_progress`、`done`（服务端也接受 `in-progress`、`In Progress` 等别名并归一化）。`--type` 接受 `issue`、`pr`（别名 `pull_request` 等由服务端归一化）。
- 省略 `--expected-version` 时，编辑/关闭/重开/删除会先读取当前版本再提交；显式传入旧版本会得到版本冲突。删除条目在 `--no-input` 或非交互终端下必须带 `--yes`。
- `--limit` 默认 30、最大 100；`--all` 逐页拉取（可配合 `--limit` 作为总数上限），与 `--page` 互斥。

示例：

```sh
# 创建项目（无需在 git 仓库里，不需要 -R）
ifg projects create "Roadmap" --description "跨仓迭代" --json

# 把不同仓库同号 Issue / PR 加入同一项目
ifg projects item add 7 alice/alpha --type issue --number 1
ifg projects item add 7 alice/alpha --type pr --number 1
ifg projects item add 7 acme/gamma --type issue --number 1

# 分页、过滤与统计（都在可见性过滤之后计算）
ifg projects item list 7 --status in_progress --type issue --limit 20 --page 2 --json
ifg projects item list 7 --all --jsonl

# 状态流转（version 2 提交，旧版本会 409）
ifg projects item edit 7 9 --status done
ifg projects close 7
ifg projects item add 7 alice/beta --type issue --number 1   # 被拒绝：项目已关闭
ifg projects reopen 7

# 原有命令仍是仓库看板
ifg project list -R alice/demo --json    # == ifg board list
```

## 权限

- 认证：所有 `/api/v1/projects*` 路由需要认证（`401 UNAUTHORIZED`）。仅项目所有者可访问；其他已认证账号得到 `403 FORBIDDEN`（`reason: project_access_denied`），CLI 退出码 4。
- PAT scope：读取需要 `repo:read`，写入需要 `repo:write`（`repo` 与 `admin` 覆盖）。写操作不移动 ref，分支受限令牌可写项目。
- 仓库受限 PAT：中间件允许 `repo` scope 的受限令牌进入 `/projects` 家族（路径段必须干净），随后服务端对**每个条目**按令牌 `repo_allowlist` 的当前 `owner/name` 过滤；添加条目也要求源仓库当前在允许列表内。项目列表的 `item_count`/`status_counts`、条目的 `pagination`/`item_count`/`status_counts` 都只统计过滤后的可见条目；隐藏条目单独 `GET`/`PATCH`/`DELETE` 返回 404，隐藏仓库的标题和路径不会出现。
- 条目可见性每次请求实时计算：项目权限 ∧ 源仓库存在且未软删除 ∧ 当前账号可读该仓库（`can_read_repo`，含协作者/组织成员/Agent owner 上限）∧ PAT 允许列表包含当前路径 ∧ 源 Issue/PR 仍存在且属于记录的 `source_repo_id`（Issue 未软删除）。协作者移除、组织成员移除、仓库改名/转移/删除/原路径重建都会立即反映（沿用仓库权限缓存的既有失效路径）。
- 关闭项目拒绝所有条目写入（`add`/`edit`/`remove`）返回 `409 PROJECT_CLOSED`；重开恢复。项目 `edit`/`close`/`reopen` 在关闭状态下仍可用。

## JSON 输出（稳定字段名）

结构化输出保留服务端字段名，未知字段在 raw 路径（`--json`）中不丢失。

- `projects list --json`：单页分页信封 `{ "data": [Project...], "pagination": {page, per_page, total, total_pages, has_next, has_prev} }`；`--jsonl`、`--template`、`--fields`、`--jq` 作用于 `data`（`--jsonl` 每行一个项目）；`--all` 输出项目数组。
- `projects item list --json`：`{ "data": [ProjectItem...], "pagination": {...}, "item_count": N, "status_counts": {todo,in_progress,done} }`；`item_count`/`status_counts` 是项目全部可见条目（不受列表过滤影响），`pagination.total` 是当前过滤下的匹配数；`--jsonl` 每行一个条目；`--all` 输出条目数组。
- `Project`：`id, owner_id, name, description, state, version, created_at, updated_at, item_count, status_counts{todo,in_progress,done}`。
- `ProjectItem`：`id, project_id, source_repo_id, repo_owner, repo_name, object_type, object_id, number, title, object_state, status, note, version, created_by, created_at, updated_at`。`repo_owner`/`repo_name`/`number`/`title`/`object_state` 是当前解析结果；仓库改名/转移后路径更新，身份字段 `source_repo_id`/`object_id` 不变。
- 其他写命令输出服务端对象；`projects item remove` 输出 `{"removed": true, "project_id": ..., "item_id": ..., "expected_version": ...}`（取消时 `removed: false`）。人类可读输出用表格/摘要，不混入 stdout 的 JSON。

## 错误与退出码

沿用 `ifg` 全局错误模型（`docs/json-compatibility.md`）：`--json` 等机器模式把错误对象作为 stderr 最后一行。

| 情况 | HTTP / 服务端 code | CLI 退出码 |
|---|---|---|
| 未认证 | 401 `UNAUTHORIZED` | 4 |
| 非项目所有者 / 源仓库不可读 / 受限 PAT 未列出仓库 | 403 `FORBIDDEN`（`reason: project_access_denied` 或通用拒绝） | 4 |
| 项目 / 条目 / 仓库 / 对象不存在，或源对象已不可见 | 404 `NOT_FOUND` | 8 |
| 输入非法（空名称、未知状态/类型、缺 `expected_version`） | 400 `BAD_REQUEST` | 1（CLI 侧用法错误为 2） |
| 版本过期 | 409 `VERSION_CONFLICT`，`error.details.current_version`，`message` 含当前版本，`reason: version_conflict` | 1（kind `conflict`） |
| 项目已关闭时写条目 | 409 `PROJECT_CLOSED`，`reason: project_closed` | 1（kind `conflict`） |
| 重复添加同一对象（含并发竞争失败方） | 409 `ITEM_ALREADY_EXISTS`，`reason: item_already_exists` | 1（kind `conflict`） |
| `--no-input` 下删除条目未带 `--yes` | CLI 用法错误 | 2 |

服务端错误体：`{"error":{"code","message","details?","reason?","hint?","retryable?","request_id"}}`；CLI 的 `--json` 错误对象含 `kind/http_status/reason/hint/message/retryable`。

## 旧服务端行为

旧 IronForge 没有 `/api/v1/projects*`，请求返回 404。`ifg projects` 在遇到 404 时检查 `GET /api/v1/collaboration/capabilities` 的 `api_capabilities` 是否包含 `projects.v1`（该接口在 PAT scope 表中属于 `admin`，普通 `repo,user` 令牌会得到 403，因此 403 视为“无法判断”而不是“不支持”）：

- `projects list` / `projects create` 的 404 只可能来自缺失路由，直接报告不支持并退出码 1；能力接口明确缺少 `projects.v1` 时其它命令同样报告该错误：

```
ifg projects ...: this server does not support cross-repository projects (HTTP 404 and no `projects.v1` capability); upgrade IronForge. `ifg project` and `ifg board` only manage repository boards: API error (HTTP 404): ...
```

- 能力接口不可读（403/401）且是带 id 的命令（`view`/`items`/`item ...`）时保留不存在语义（退出码 8），消息提示“not found, or the server predates cross-repository projects (upgrade IronForge if the project exists)”。

任何情况下都**不会**回退到创建仓库看板或调用 `/repos/.../boards`。服务端新能力在 `api_capabilities` 追加 `projects.v1`。

## 契约与测试

`ifg-client` 在契约测试中核对 11 个跨仓项目操作。运行 `bash scripts/e2e-docker.sh --projects`，验证权限过滤、版本冲突、项目状态、源仓库生命周期与旧看板命令。
