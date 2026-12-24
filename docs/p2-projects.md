# P2 A 组 · 跨仓项目（`ifg projects` / IronForge `/projects`）

状态：已实现（0.12.0 + IronForge 服务端变更）｜可信度：确认｜来源：`crates/ifg/src/cmd/projects.rs`、`crates/ifg-client/src/projects.rs`、IronForge `docs/design/projects.md`、`crates/rg-http/src/api/projects.rs`

## 是什么

个人拥有、默认私有的跨仓项目：把同一 IronForge 实例内多个仓库的 Issue / PR 收进一个项目，用内建状态 `todo`、`in_progress`、`done` 做项目内流转。项目操作**不需要当前 Git 仓库**，不读取也不要求 `-R`。

- 关联身份：`project_id + source_repo_id + object_type + object_id`（数据库稳定 ID，不是仓库名或 Issue/PR 编号）。仓库改名、转移、删除、原路径重用都不会把旧条目挂到别的仓库上。
- 状态只存在项目内，不回写 Issue / PR。
- `ifg project`（单数）仍然且只是 `ifg board` 的别名，仓库看板行为、`-R` 解析、JSON 和位置语义完全未变；新入口是 `ifg projects`（复数）。外部扩展若以 `projects` 为命令名会被内置命令遮蔽（与其它内置命令一致），需改名或通过 `ifg extension exec` 调用；扩展名解析在内置命令之后，因此不会影响本命令。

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

## OpenAPI 与契约

- 服务端 11 个 `/projects*` 路由与 DTO 均已注册到 `crates/rg-http/src/openapi.rs`（tag `Projects`），运行实例的 `/api-docs/openapi.json` 可见。
- 未刷新固定快照 `fixtures/openapi/openapi-v0.7.0.json`；`fixtures/openapi/uncovered.txt` 以 `p2-projects` 注释登记了 11 条精确 `METHOD PATH`。快照随下一版本重同步后删除这些条目即可（契约测试会在条目被覆盖却仍留在 uncovered 时失败并提示移除）。
- `crates/ifg-client/src/contract.rs` 的 `USED_PATHS` 包含全部 11 条路径。

## 测试与 E2E

- `cargo test -p ifg --test projects`：wiremock CLI 测试（含 `ifg project` 与 `ifg board` 输出一致性、旧服务端提示升级且不访问 boards、schema 分类）。
- `cargo test -p ifg-client --test projects`：客户端路径/查询/请求体/错误解析与 raw/typed 一致性。
- `cargo test -p ifg --test contract` / `contract` 相关：覆盖路径均在快照或 uncovered 中。
- IronForge：`cargo test -p rg-http --test projects_tests`、`cargo test -p rg-db --test projects_migration -- --ignored`、`cargo test -p rg-http --test http_contracts`。

真实 E2E 入口 `tests/e2e/tests/p2_projects.rs`（独立测试入口，默认 ignored）：

```sh
# 需要先构建包含本组服务端改动的临时 IronForge 镜像
#   docker build --build-arg IRONFORGE_BUILD_COMMIT=$(git rev-parse HEAD) -t ironforge:ifg-p2-projects .
# 启动一次性容器（随机回环端口，临时数据目录），记录能力接口报告的构建 SHA：
#   docker run -d -p 127.0.0.1::8080 -e IRONFORGE_JWT_SECRET=$(openssl rand -hex 32) \
#     ironforge:ifg-p2-projects
#   URL=http://127.0.0.1:<port>
#   curl -s -H "Authorization: Bearer <任意 PAT>" $URL/api/v1/collaboration/capabilities
# 运行（清除外部 PAT）：
cd /Users/yuqu/.codex/worktrees/ifg-p2-projects/ifg
env -u IFG_E2E_PAT -u IRONFORGE_PAT \
    CARGO_BIN_EXE_ifg=$PWD/target/debug/ifg IFG_E2E_URL=$URL \
    cargo test --locked -p ifg-e2e --test p2_projects -- --ignored --nocapture
```

主控接入 `scripts/e2e-docker.sh` / `scripts/e2e.sh` 的 `--projects` 时，只需在场景参数和分发处追加 `cargo test -p ifg-e2e --test p2_projects --locked -- --ignored --nocapture`（本组未改公共分发脚本，避免与其他组冲突）。E2E 使用一次性容器、临时账号、私库、临时 `HOME`/`XDG_CONFIG_HOME`，不连接生产服务。

## 公共文件冲突点（本组增量）

- `ifg`：`crates/ifg/src/cli.rs`（`Command::Projects` 与 `ProjectsCommand`/`ProjectsItemCommand`）、`main.rs`（分发一处）、`cmd/mod.rs`（模块 + `STRUCTURED_OUTPUT` 追加 `projects`）、`cmd/schema.rs`（`WRITE`/`DESTRUCTIVE` 追加）、`crates/ifg-client/src/lib.rs`（模块与导出）、`crates/ifg-client/src/contract.rs`（11 条路径）、`fixtures/openapi/uncovered.txt`（11 条登记）、`man/`（`ifg-projects.1` 生成）。
- IronForge：`crates/rg-db/src/{entities,ops,migrations}/mod.rs`、`crates/rg-core/src/lib.rs`、`crates/rg-core/src/auth/route_meta.rs`、`crates/rg-http/src/{lib.rs,openapi.rs,error.rs,api/mod.rs,api/collab_capabilities.rs}`、`crates/rg-http/tests/http_contracts/route_metadata_tests.rs`（为 `/projects` 家族补 oracle）、`docs/README.md`。
- 迁移名 `m20261224_120001_create_projects` 独立于其他组（如 `m20261224_140001_*`），注册在迁移列表末尾；回退测试按名称定位目标迁移。
