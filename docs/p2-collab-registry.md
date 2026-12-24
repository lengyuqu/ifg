# P2 D 组：协作模板、任务组、健康度、搜索与 MCP 注册表

本组把 IronForge 已有的协作与 MCP 注册表 HTTP 能力接入 `ifg`，并补齐
`extension upgrade` / `skill update` 预览的结构化诊断。只使用现有服务端接口，
不新增服务端 API、迁移或依赖；`ifg-client` 的契约测试已覆盖本组用到的全部
路径（均在 `fixtures/openapi/openapi-v0.7.0.json` 中，无需 `uncovered.txt` 豁免）。

---

## 1. 命令总览

### 1.1 协作模板（`ifg collab template …`）

| 命令 | HTTP 接口 | 权限 | 说明 |
|---|---|---|---|
| `ifg collab template list [--cursor C] [--limit N]` | `GET /repos/{o}/{n}/collaboration/templates` | 协作读（仓库 owner/协作者/组织成员/可写者） | 按创建时间倒序，最新版本内嵌在每项 `version` 中 |
| `ifg collab template view <ID> [--version N]` | `GET …/templates/{id}?version=` | 协作读 | 默认最新版本；`--version` 读取不可变历史版本 |
| `ifg collab template create --file <PATH\|->` | `POST …/templates` | 仓库 **admin**（`can_admin_repo`，每次从数据库判定） | 文件是完整 `CreateTemplateRequest` JSON 对象，原样发送；含幂等键 `client_template_id` |
| `ifg collab template publish <ID> --file <PATH\|->` | `POST …/templates/{id}/versions` | 仓库 admin | 发布新不可变版本；请求需含 `client_version_id`、`expected_version` 及模板内容 |
| `ifg collab template create-task --session-file <F> --file <PATH\|->` | `POST …/tasks/from-template` | 协作写 + **会话凭据**（服务端 `acting_session`） | 必须提供 `--session-file`；请求含 `client_task_id`、`template_id`、可选 `version`、`params` 等，原样发送 |
| `ifg collab template source <TASK_ID>` | `GET …/tasks/{id}/template` | 协作读 | 返回任务固定的模板版本、快照、`rules_commit`、`newer_version_available` |

结构化请求示例（`template create`）：

```json
{
  "client_template_id": "tpl-bugfix-1",
  "name": "Bugfix",
  "title_pattern": "Fix {area}",
  "goal": "Correct the defect",
  "deliverables": ["patch"],
  "checklist": [{"text": "tests added", "required": true}]
}
```

`template publish` 的请求示例（`expected_version` 是发布者看到的当前
`latest_version`；过期会得到 `409 VERSION_CONFLICT`）：

```json
{
  "client_version_id": "tpl-bugfix-v2",
  "expected_version": 1,
  "title_pattern": "Fix {area} now",
  "goal": "Correct the defect v2",
  "deliverables": ["patch", "docs"],
  "checklist": [{"text": "tests added", "required": true}]
}
```

`template create-task` 的请求示例（`client_task_id` 对同一会话幂等）：

```json
{
  "client_task_id": "task-1",
  "template_id": "TEMPLATE_UUID",
  "version": 1,
  "params": {"area": "auth"},
  "notes": "see issue",
  "owner_session_id": null,
  "branch": "fix/auth",
  "paths": ["src/auth.rs"],
  "rules_ref": "main"
}
```

行为保证：

- 版本不可变：发布 v2 后，`template view <ID> --version 1` 仍返回 v1；
  `template source <task>` 返回该任务固定的 `template_version`、`snapshot`
  （v1 的 `title_pattern`/`goal`/checklist 等副本）以及
  `template_latest_version`、`newer_version_available: true`。
- 幂等：相同键 + 相同请求体重放返回同一对象（HTTP 200，`replayed: true`），
  相同键 + 不同请求体返回 `409 IDEMPOTENCY_KEY_REUSED`；不会生成第二个模板或任务。
- 任务创建必须带会话凭据；同会话重试返回 `replayed: true` 且任务 id 不变。
- `--file -` 从标准输入读取；输入允许 UTF-8 BOM；非 JSON 或非 JSON 对象在发请求前以退出码 2 拒绝。

### 1.2 跨仓任务组（`ifg collab group …`）

| 命令 | HTTP 接口 | 权限 |
|---|---|---|
| `group create --key K --title T [--description D]` | `POST …/groups` | 锚点仓库协作写；可用 `--session-file` 以会话身份写入 |
| `group view <ID> [--limit N]` | `GET …/groups/{id}?limit=` | 锚点协作读；`version` 只返回给锚点可写者 |
| `group links <ID> [--limit N] [--cursor C]` | `GET …/groups/{id}/links` | 锚点协作读；每条链接额外要求对目标仓库有协作读 |
| `group add-link <ID> --key K --target-repo-id ID [--target-task T] [--commit SHA] --expected-version V` | `POST …/groups/{id}/links` | 锚点 **和** 目标仓库都有写权限；目标不可见与不存在均返回 404 `target repository not found` |
| `group remove-link <ID> <LINK_ID> --key K --expected-version V` | `DELETE …/groups/{id}/links/{link_id}`（带请求体） | 同上；软删除（写入 `removed_at`） |

- 目标仓库使用数字 `target_repo_id`（不是 `owner/name`）；`--target-task` 是目标仓库的协作任务 id，`--commit` 是目标仓库存在的完整 40/64 位 commit id，两者至少提供一个（本地先校验，缺失则退出码 2 不发请求）。
- `--expected-version` 是组当前的 `version`；每次成功添加/移除使组版本 +1，过期返回 `409 VERSION_CONFLICT`。
- 重复活跃链接返回 `409 LINK_ALREADY_EXISTS`；移除已移除链接（不同 key）返回 `409 LINK_ALREADY_REMOVED`；相同请求重放保持幂等（状态码 200，版本不再变化）。
- 可见性：读者看不到的目标仓库链接会被静默省略；`items` 长度、`has_more`、`next_cursor` 只基于调用者可见链接计算，响应不返回总数（无 `total`），不泄漏隐藏链接数量。`group view` 返回的 `notice` 提醒：`title`/`description` 属于锚点仓库协作数据，对所有锚点读者可见。
- 写操作带 `--session-file` 时发送会话头并以会话作为 actor；不带时走用户门（agent 账号会被服务端拒绝）。

### 1.3 协作健康度（`ifg collab health …`，仓库 admin）

| 命令 | HTTP 接口 | 说明 |
|---|---|---|
| `health show [--from RFC3339] [--to RFC3339] [--metrics CSV]` | `GET …/health` | `--from` 含、`--to` 不含且不能在未来；默认最近 7 天；`--metrics` 默认全部（`blocked_tasks,blocked_duration,handoff_waiting,open_questions,stale_path_claims`） |
| `health tasks --metric M [--from] [--to] [--limit N] [--cursor C]` | `GET …/health/tasks` | 下钻到具体任务，按 task id 键集分页；`M` 取值 `blocked_at_to`、`entered_blocked`、`blocked_duration`、`handoff_waiting`、`open_questions`、`unknown_state` |
| `health baseline [--yes]` | `POST …/health/baseline` | 为尚无事件的记录建立观察基线（不是清理或重置历史数据）；**必须显式确认** |

- `health baseline` 默认交互确认；`--no-input`（或 `IFG_NO_INPUT=1`）且未传 `--yes` 时以退出码 2 拒绝且不发请求；传入 `--yes` 才执行写请求。其他命令不隐式建立基线。
- 健康指标只来自平台事件日志，不按 session/agent 拆分，不返回消息正文；数据覆盖开始前的窗口不会被当作 0。
- 非 admin（包括普通外部账号）调用返回 403（CLI 退出码 4）。

### 1.4 协作实时搜索（`ifg collab search <KIND> <Q>`）

```sh
ifg collab search task needle --limit 20 --cursor CURSOR -R owner/repo --json
```

- `KIND`：`task`、`question`、`decision`、`handoff`、`message`、`work_package`。
- `Q`：1–256 字节的字面子串，拒绝 `%`、`_`、`\` 等 LIKE 元字符（400）。
- 作用域仅当前仓库；只返回 `items`（`kind/id/task_id/created_at/origin`）、`next_cursor`、`queried_at`、`consistency`，不返回总数或正文片段；游标每次重新鉴权，不是快照。
- 对私有仓库无协作读权限的账号返回 403，且不会出现在任何计数/结果中。

---

## 2. MCP Server 注册表（`ifg mcp registry …`）

`mcp config` / `mcp doctor` 保持不变；新命令均只读取或发布**元数据**，不执行、
不安装、不联系清单中声明的远端地址，也不写任何 MCP 客户端配置。

| 命令 | HTTP 接口 | 权限与范围 |
|---|---|---|
| `mcp registry search [QUERY] [--owner O] [--repo-name R] [--limit N] [--cursor C]` | `GET /mcp-servers?q=&owner=&repo=&limit=&cursor=` | 全局可见目录：匿名仅公开仓库，登录后为可读仓库；按仓库限定的 PAT 会被该路由拒绝（改用 `list`） |
| `mcp registry list` | `GET /repos/{o}/{n}/mcp-servers` | 目标仓库注册表（`-R` 或 checkout）；返回 `{"servers":[…]}` |
| `mcp registry view <NAMESPACE/SERVER>` | `GET …/mcp-servers/{namespace}/{server}` | 返回服务名、描述、`latest_version`、版本列表（`version/digest/yanked/created_at`） |
| `mcp registry resolve <NAMESPACE/SERVER> [--constraint C]` | `GET …/mcp-servers/{namespace}/{server}/resolve?constraint=` | Cargo 语义化版本范围（`^1.2`、`~1.2.3`、`>=1, <2`、`=1.2.3`）；空/`latest` 表示任意 |
| `mcp registry version <NAMESPACE/SERVER> <VERSION>` | `GET …/mcp-servers/{namespace}/{server}/versions/{version}` | 精确版本清单（`manifest` 原样返回，含 `digest`、`size`、`endpoints`、`origin`） |
| `mcp registry publish --file <PATH\|->` | `POST /repos/{o}/{n}/mcp-servers`，体为 `{"server": manifest}` | 目标仓库写权限；文件是 `server.json` 清单对象 |

说明：

- **全局目录与仓内注册表区分**：`search` 面向跨仓库发现（`/mcp-servers`），
  `list/view/resolve/version/publish` 面向 `-R` 指定仓库的注册表
  （`/repos/{owner}/{name}/mcp-servers`）。
- **命名空间**：服务名必须是恰好两段 `namespace/server`（服务端规则
  `^[a-zA-Z0-9.-]+/[a-zA-Z0-9._-]+$`，不允许纯点段）；`a/b/c`、空段、
  含空白/控制字符的输入在本地以退出码 2 拒绝。路径段按需编码。
- **版本与冲突**：精确版本发布后不可变；同版本同规范化清单重放返回
  `existing: true`（HTTP 200，不产生重复版本）；同版本不同清单返回
  `409 VERSION_IMMUTABLE`。`resolve` 只在非 yanked 版本中选择最高匹配版本，
  无匹配返回 `404 NO_MATCHING_VERSION`（`error.details.available` 给出可用版本）；
  非法约束返回 `400 MCP_CONSTRAINT_INVALID`。
- **权限**：读需要仓库读权限（CI token 还需 `packages:read`）；发布需要仓库
  写权限并保持已归档仓库只读；权限撤销后下一次请求即拒绝（服务端写权限不走
  过期缓存）。非成员读/写分别得到 403。
- **安全边界**：发布清单只作为数据存储和返回；`description`、未知字段中的
  `<script>`、指令式文本均原样展示并带 `origin: "user_content"`，清单
  `ownership` 始终是 `"unverified"`，不代表 ifg 验证了发布者或远端。
  E2E 只向隔离测试仓库发布虚构清单，不包含真实凭据。
- `--limit` 本地校验 1..=100（默认 20）。若旧服务端忽略 `owner`/`repo`
  筛选且响应未确认 `applied_filters`，CLI 会在 stderr 警告并在当前页做本地
  过滤，避免把未过滤结果当作筛选结果（见已知限制）。

---

## 3. 分发预览诊断（扩展与 Skill）

既有命令 `ifg extension upgrade --all --dry-run` 与
`ifg skill update --all --dry-run` 不重复实现，只做兼容性增补。

### 3.1 JSON 形状与字段

- `ifg extension upgrade … --json` 顶层是 **数组**（此前不支持结构化输出，
  现已在 schema 标记为 write + 支持 JSON）。
- `ifg skill update … --json` 顶层**仍是数组**，原有键（`name/ok/action/dry_run/from_version/to_version/owner/repo/path/content_digest/archive_digest/commit/error`）保持。

两类结果项均包含/新增：

| 字段 | 含义 |
|---|---|
| `name`、`ok`、`action`、`dry_run` | `action`：扩展 `upgraded`/`would_upgrade`/`current`/`skipped`/`failed`；Skill `updated`/`current`/`failed` |
| `from_version`、`to_version` | 当前版本与已解析目标版本（无法解析或失败时为 `null`） |
| 来源 | 扩展：`source`（`remote`/`local`）、`origin`（`OWNER/REPO`）、`installed_tag`；Skill：既有 `owner`、`repo` |
| 目标 | `target`：扩展为 `{tag, version, asset, asset_sha256}`；Skill 为 `{version, commit, content_digest, archive_digest}` |
| `verification.source` | 来源验证状态：`digest_recorded_not_verified`（扩展预览仅解析到已记录 SHA-256，未下载）、`digest_verified`（实际下载并校验通过）、`server_built_from_commit`（Skill 清单 `source_verified=true` 且归档摘要与 resolve 一致）、`resolved_not_verified`（Skill 预览只做 resolve，未下载清单/归档）、`not_applicable`（本地扩展）、`not_verified`（失败） |
| `verification.signature` | 出版商签名/证明：`status: "unavailable"`、`provided: false`，明确说明 IronForge 不提供 release attestation / 发布者签名 API；同一服务端记录的摘要只证明完整性，不证明发布者身份 |
| `reason` | 跳过/已是当前/失败原因（`failed` 时同时保留既有 `error` 对象） |

示例（`extension upgrade --all --dry-run --json`）：

```json
[
  {
    "name": "hello",
    "ok": true,
    "action": "would_upgrade",
    "dry_run": true,
    "from_version": "1.0.0",
    "to_version": "1.1.0",
    "source": "remote",
    "origin": "alice/ifg-hello",
    "installed_tag": "v1.0.0",
    "target": {"tag": "v1.1.0", "version": "1.1.0", "asset": "ifg-hello-aarch64-apple-darwin", "asset_sha256": "…64 hex…"},
    "verification": {
      "source": {"status": "digest_recorded_not_verified", "verified": null, "detail": "…"},
      "signature": {"status": "unavailable", "verified": false, "provided": false, "detail": "…integrity only…"}
    },
    "reason": null,
    "error": null
  },
  {"name": "localone", "ok": true, "action": "skipped", "source": "local", "reason": "installed from a local path…", "…": "…"}
]
```

预览行为：

- 预览只做读取（release/asset 元数据或 skill resolve），**不下载归档**、
  不安装、不执行、不覆盖本地文件；Skill 预览也不再创建锁文件
  `.ifg-skills.lock`。测试对扩展目录 / Skill 安装根做递归文件快照比对，
  预览前后完全一致。
- 扩展预览若解析到的资产缺少记录的 SHA-256，会作为 `failed`（退出码 1）
  并给出原因，而不是假装可以升级。
- 扩展单个名称失败或本地安装（在 `--json` 下）仍输出数组并返回非零退出码；
  `--all` 中单个失败不阻止其余扩展升级，最终退出码非 0。
- 非结构化（文本）输出保持原格式。

---

## 4. 错误、退出码与旧服务端

| 情况 | CLI 行为 |
|---|---|
| 成功（含幂等重放） | 退出码 0，输出服务端 JSON（`--json`） |
| 参数/本地输入错误（非 JSON 对象、无效 `namespace/server`、缺少 `--file`/`--session-file`、`--no-input` 下未确认基线） | 退出码 2，不发请求 |
| 401/403（认证/权限/管理员限制） | 退出码 4，stderr 含服务端错误信息 |
| 404 结构化错误（模板/版本/链接/服务不存在，`NO_MATCHING_VERSION` 等） | 退出码 8，保留服务端错误码/详情 |
| 409（`VERSION_CONFLICT`、`IDEMPOTENCY_KEY_REUSED`、`LINK_ALREADY_EXISTS`、`LINK_ALREADY_REMOVED`、`VERSION_IMMUTABLE`、`SESSION_EXPIRED`） | 退出码 1，stderr 显示服务端消息及协作错误码 |
| 旧服务端返回**无结构化错误码的 404/405** | 退出码 8，提示“the server may predate …”（模板/组/健康/搜索/MCP 注册表） |
| 旧服务端/代理返回 **HTML 页面而非 JSON** | 退出码 1，明确提示返回了 HTML 页面、实例可能较旧或被代理拦截 |

`ifg schema` 分类（读/写）：

- 读：`collab template list/view/source`、`collab group view/links`、
  `collab health show/tasks`、`collab search`、`mcp registry search/list/view/resolve/version`。
- 写：`collab template create/publish/create-task`、`collab group create/add-link/remove-link`、
  `collab health baseline`、`mcp registry publish`、`extension upgrade`、`skill update`。
- 本组命令不接受全局 `--idempotency-key`（幂等键由协作请求体的
  `client_*_id` 或服务端发布语义提供）。

帮助与 man 页：`--help` 与 `ifg schema` 来自同一 clap 定义；`man/ifg-collab.1`、
`man/ifg-mcp.1` 已通过 `scripts/gen-man.sh` 重新生成（`check.sh` 会校验不漂移）。

---

## 5. 测试与验收

```sh
# 单元/契约/CLI（无外部服务）
cargo test -p ifg-client --test contract --locked
cargo test -p ifg-client --test p2_collab_registry --locked
cargo test -p ifg --test p2_collab_registry_cli --locked
cargo test -p ifg --test p2_distribution_diagnostics --locked
bash scripts/check.sh
```

真实 E2E 入口：`tests/e2e/tests/p2_collab_registry.rs`（需要用当前工作树编译的
`ifg` 二进制和隔离实例；清除外部 `IFG_E2E_PAT`）：

```sh
# 1. 启动一次性容器（P1 基线镜像；如有本组 IronForge 改动替换为临时镜像）
tmp=$(mktemp -d)
printf 'IRONFORGE_JWT_SECRET=%s\n' "$(openssl rand -hex 32)" > "$tmp/env"
cid=$(docker run -d -p 127.0.0.1::8080 --env-file "$tmp/env" \
  --tmpfs /data:rw,exec,mode=1777 \
  ironforge:ifg-p1-972f46af1d3a)
port=$(docker port "$cid" 8080/tcp | sed -n 's/^127\.0\.0\.1://p')
# 2. 构建二进制并运行
cargo build -p ifg --locked
env -u IFG_E2E_PAT IFG_E2E_URL="http://127.0.0.1:$port" \
  CARGO_BIN_EXE_ifg="$PWD/target/debug/ifg" \
  cargo test --locked -p ifg-e2e --test p2_collab_registry -- --ignored --nocapture
# 3. 清理
docker rm -f "$cid"; rm -rf "$tmp"
```

E2E 覆盖（3 个 `#[ignore]` 用例）：

1. 模板 v1 创建任务 → 发布 v2 → 回查 v1/任务来源；幂等重放与冲突；组创建/关联/分页/移除/可见性（跨私有目标仓库）；权限撤销；健康度与基线单独确认；仓库作用域搜索与分页；会话结束后 `SESSION_EXPIRED`；非成员 403/404。
2. MCP 发布（文件/stdin）、重放、`VERSION_IMMUTABLE`、乱序版本与精确版本/范围/无匹配解析；全局目录搜索与仓库限定搜索、匿名/无关账号不泄漏私有条目；写权限授权与撤销；恶意清单仅作数据展示；非法命名与本地输入错误。
3. 扩展与 Skill 升级预览：JSON 字段、来源验证/签名分开说明、安装目录快照前后一致、未下载归档；Skill 预览不产生锁文件；扩展本地安装跳过原因。

### 主控接入公共 E2E 脚本（本组未修改公共脚本）

后续主控可在 `scripts/e2e.sh` 与 `scripts/e2e-docker.sh` 的允许场景中新增
`--collab-registry`，并分别指向：

```sh
# scripts/e2e.sh
if [[ "${1:-}" == --collab-registry ]]; then
    exec cargo test --manifest-path "$manifest" -p ifg-e2e --test p2_collab_registry --locked -- --ignored --nocapture
fi
```

```sh
# scripts/e2e-docker.sh：在 case 的白名单中加入 --collab-registry 即可
```

---

## 6. 变更范围、依赖与限制

- 仅修改 `ifg` 仓库；IronForge 无改动（未发现需要修复的真实服务端缺陷），
  因此使用 `ifg` Cargo.toml 固定的基线镜像
  `ironforge_image_id = sha256:6120d8406d865acffab959819e410044ea5f1dec9adf7e4a0582370ced91e5e6`
  （`ironforge:ifg-p1-972f46af1d3a`，能力接口报告构建 SHA
  `972f46af1d3a8c7176a97aaf11c8e31680452078`）。
- 无迁移、无新增依赖、无 `Cargo.lock` 变更。
- 已知限制：
  - `mcp registry search --owner/--repo-name` 在忽略筛选参数的旧服务端上只能对
    当前页做本地过滤并警告（服务端游标按原始页推进）；新服务端返回
    `applied_filters`，由服务端完成筛选与分页。
  - `collab template create/publish` 需要仓库 admin（服务端规则），普通写
    协作者不能管理模板。
  - `collab template create-task` 必须带 `--session-file`（服务端只接受会话
    角色创建任务）。
  - 健康度接口只对仓库 admin 开放，不提供 per-session/per-agent 指标。
  - 发布者签名/证明：IronForge 无相关 API，诊断中始终标记 `unavailable`；
    B 组若新增 release 选版/签名公共逻辑，应复用同一事实表述。
