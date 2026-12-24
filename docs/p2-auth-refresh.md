# P2 C 组 · 凭据有效期、重新授权与组织访问诊断

本文档描述 `ifg` 的 `auth status` 增强、`auth refresh` 重新授权、
`auth status --org ORG` 只读组织诊断，以及配套的 IronForge 只读接口和后续
组织级授权/可变 scope 的协议设计。

## 1. `ifg auth status`

原字段、表头和退出码不变；新增凭据元数据字段。凭据来源仍由 `source`
（`env` / `config-dir` / `default`）和 `config_dir` 表示，并额外提供
`credential_source` 作为同一事实的稳定字段名。

### 新增 JSON 字段

| 字段 | 含义 |
|---|---|
| `credential_kind` | `personal_access_token`、`session`，服务端未提供时为 `null` |
| `credential_state` | `active` / `expired` / `revoked` / `rejected` / `unreachable` / `no_credential` / `unknown` |
| `scopes` | 当前凭据的 scope 数组；未知为 `null` |
| `scope_status` | `known` 或 `unknown` |
| `repo_restricted` | `true` 表示服务端元数据给出仓库 allow-list；`false` 表示无限制；`null` 未知 |
| `repos` | 受限时的 `owner/name` 数组；未知或未受限为 `null` |
| `ref_restricted` / `refs` | 分支限制及其 allow-list；未知为 `null` |
| `expires_at` | RFC 3339；`null` 且 `expiry_known=true` 表示服务端报告“永不过期” |
| `expiry_known` | 是否知道到期语义；旧配置/旧服务端/环境变量缺少资料时为 `false` |
| `expired` | 是否已过期（只根据已证实的到期时间） |
| `expiring_soon` | 未过期且剩余时间不超过 14 天 |
| `expires_in_seconds` | 剩余秒数（已过期为负数）；未知为 `null` |
| `diagnosis` | `{ "state", "basis", "reasons": [...] }`，诊断依据与可证实原因 |

`diagnosis.basis` 取值：`server-metadata`、`recorded-metadata`、
`recorded-metadata+http-probe`、`recorded-metadata+server-rejection`、
`recorded-offline`、`http-probe`、`http-offline`、`local-config`、`unknown`。

### 状态判定（只报告可证实原因）

1. **服务端元数据优先**：`GET /users/me/credential` 返回 `active` 或
   `expired` 时直接采用，并展示 scopes、仓库/分支限制和到期时间。
2. **无过期时间**：元数据中 `expires_at: null` 且 `expiry_known=true`。
3. **已过期**：服务端元数据 `state=expired`，或本地记录（
   `hosts.toml` 的 `credential` 表，含 token SHA-256 前缀匹配）的到期时间已过。
4. **被撤销**：仅当该 token 的本地记录与当前 token 指纹一致、记录未到期，
   且服务端当前拒绝该凭据时，报告 `revoked`。没有本地记录时只能报告
   `rejected`，并在 `reasons` 说明无法区分过期/撤销/无效——不猜测。
5. **权限不足**：`user_scope`/`repo_scope` 的 `denied` 保持原语义；若探针
   收到 403（PAT 中间件已解析出有效 token，但 scope 或仓库 allow-list 拒绝），
   `diagnosis.reasons` 明确写“token 已被接受、该请求被 scope/仓库限制拒绝”。
6. **无法联网**：元数据探针或探针传输失败时 `credential_state=unreachable`，
   退出码仍为 0（原契约）。
7. **未知**：旧服务端没有元数据路由（404/405，仓库受限 token 在旧服务端
   还可能得到 403）、旧配置无记录、环境变量 PAT 且服务端缺资料时，
   `scope_status=unknown`、`repo_restricted=null`、`expiry_known=false`，
   绝不按用户名、token 名称或 token 列表猜测当前令牌。
8. **不列出 PAT**：诊断只调用当前凭据的元数据接口和既有 `/users/me`、
   `/repos/...` 探针，不调用 `GET /users/tokens`。

文本模式保留原 8 列表格和 stderr 图例，并在 stderr 追加每个 host 的凭据摘要；
`expired`、`expiring_soon`、`revoked`/`rejected` 会打印重新授权提示；结构化
模式只输出 JSON，不把这些提示混入 stderr。

示例：

```sh
ifg auth status
ifg auth status --json
```

## 2. `ifg auth refresh`

`auth refresh` 是**重新授权**：重新登录（粘贴/管道新 PAT 或浏览器设备流），
不向服务端做 refresh token 交换，不触发 SSO 提供方的 refresh，也不自动撤销
旧令牌。

### 用法

```sh
# 读取新 token（终端隐藏输入或管道 stdin；--with-token 明确读 stdin）
ifg auth refresh --with-token < new.token
ifg auth refresh --web --no-browser --host https://forge.example.com
# 选择实例与已保存账号；--user 刷新非当前账号时当前账号保持不变
ifg auth refresh --host forge --user agent --with-token
```

选项：`--with-token`、`--web/-w`、`--no-browser`（需 `--web`）、`--user/-u`。
实例选择：`--host NAME|URL`（只匹配已配置实例，不新增）> `IRONFORGE_URL`
（与已配置实例匹配）> 唯一已配置/默认实例。

### 校验后才原子切换

写入前只做只读请求，依次验证：

1. **旧凭据约束**：读取旧 token 的实时元数据（有效或过期均可）；若旧 token
   已被撤销/旧服务端无元数据，则使用与当前 token 指纹一致的本地记录。
   旧配置无记录且无法实时读取时**失败关闭**，提示改用 `auth login` 显式替换。
2. **新凭据**：调用目标实例的 `GET /users/me/credential`，要求 `state=active`、
   `kind=personal_access_token`、未过期。
3. **同一账号**：新凭据用户名必须等于旧账号；不同立即拒绝。
4. **权限不扩散**：scope 集合必须与旧凭据一致；仓库 allow-list 的有无及集合、
   分支 allow-list 的有无及集合必须一致。仓库受限 PAT 改为无限制、scope 多出
   或减少、限制列表变化都拒绝。
5. **原仓库访问**：若旧配置带 `validated_repo`，用新凭据验证该仓库的认证读取
   （`starred` 探针）仍成功。
6. **写入**：
   - `token_store="file"`（或 `IRONFORGE_CONFIG_DIR` 生效时）：通过 `config::update`
     在独占锁内校验旧条目未并发变化，原子替换。
   - `keyring`：先生成新 slot（`host#user#refresh-<nonce>`）写入新 token；写入
     失败立即中止，旧条目完全未动。配置写入失败则删除新 slot。配置提交成功后
     再尽力删除旧 slot，删不掉只警告，不影响新凭据。
7. **旧令牌**：默认不调用 DELETE/撤销接口；成功输出明确提示旧令牌仍有效，
   需在 Web UI（Settings → Tokens）确认新凭据可用后自行撤销。

### 失败与安全边界

| 场景 | 行为 |
|---|---|
| 设备授权拒绝 / 超时 / 用户取消 | 非零退出（通常 4），配置文件字节不变，旧 token 仍可用 |
| `--no-input` 未带 `--with-token`/`--web` | 退出码 2，不读 stdin、不阻塞 |
| `--no-input` + `--with-token` | 正常从 stdin 读取，不打印秘密 |
| `--no-input` + `--web` | 退出码 2，设备授权需要浏览器批准 |
| `IRONFORGE_PAT` 已设置 | 退出码 2，拒绝覆盖环境变量凭据，不发请求 |
| 账号不一致 / scope 不一致 / 放宽仓库或分支限制 | 退出码 4，配置不变 |
| 旧凭据约束无法验证（旧配置/旧服务端/无记录） | 退出码 4，配置不变，新 token 不会被发送 |
| 密钥环写入失败 | 非零退出，旧 keyring 条目与配置不变；不会退回文件写入 |
| 配置原子写入失败 | 非零退出，旧文件不变；新 keyring slot 回滚删除 |
| 其他实例 / 保存账号 | 只改目标条目；其他 host 与当前账号不变 |

stdout/stderr、错误消息与 `-v`/`-vv` 调试日志都不包含旧 token 或新 token；
`ifg-client` 不记录请求头中的 `Authorization`。

已知限制（无法在自动化测试中真实覆盖，需人工/平台环境验证）：系统密钥环
（macOS Keychain / Windows Credential Manager / Linux secret-tool）真实写入
失败路径、交互式浏览器打开、终端隐藏输入。其余取消/拒绝/超时/写入失败均由
mock 与真实服务端测试覆盖。

## 3. `ifg auth status --org ORG`

只读诊断：`GET /orgs/{name}/access`（新服务端）或旧服务端回退
`GET /orgs/{name}`。输出区分三层事实，不推断整个组织的读写权：

- `request_authorized` / `request`：本次凭据的授权事实（需要的 scope
  `repo:read`，token scopes、是否仓库受限）。
- `membership`：当前账号在该组织的成员身份与角色（`owner`/`admin`/`member`/
  非成员），不列出其他成员。
- `repositories`：**仅当前账号可读的**组织仓库及逐仓库的
  `can_read`/`can_write`/`can_admin`；隐藏仓库不出现、不计数。

JSON 字段：`host`、`url`、`org`、`status`（`ok` / `denied` / `rejected` /
`not_found` / `unsupported` / `unreachable` / `error`）、`request_authorized`、
`credential`（与 `auth status` 同构的脱敏元数据）、`organization`、`request`、
`membership`、`access`、`repositories`、`diagnosis`（字符串数组）。

处理规则：

| 现象 | 结果 |
|---|---|
| 200 | `status=ok`，展示成员身份与可读仓库；无仓库可读时 `repositories=[]` |
| 403 | `status=denied`；按凭据元数据解释：缺少 `repo:read`，或仓库受限 token 的组织路由在 allow-list 之外，或服务端额外账户规则 |
| 401 | `status=rejected`，结合 `credential.state`（如 `expired`）与原因 |
| 404（新服务端） | `status=not_found`，私有且不可见的组织与不存在同名同形，不泄漏存在性 |
| 404 + 元数据路由不可用（旧服务端） | 回退 `GET /orgs/{name}`：200 → `status=unsupported` 仅展示 `name`/`visibility`，成员与仓库未知；404 → `status=not_found` 并说明可能旧服务端 |
| 断网/连接失败 | `status=unreachable`，退出码 0（诊断结果） |
| 无 token / 多 host 未指定 | 退出码 4 / 退出码 2；`--host` 可达指定实例或名称 |

## 4. IronForge 新增只读接口

### `GET /api/v1/users/me/credential`

- 自省接口：只返回**调用方自己出示的凭据**的元数据，不需要也不接受 token id
  参数，不扩大现有路由权限。路由元数据声明为 `self_info`（`PatScope::Public`），
  由 handler 自己认证：有效 PAT（任意 scope，包括仓库受限 PAT）由 PAT 中间件
  转为带 `tid` 的 JWT；普通登录会话由 `validate_session` 认证；过期 PAT 未
  被中间件转换时，handler 按 SHA-256 哈希查询 token 行并返回 `state=expired`
  （仍要求归属该活跃账号）；未知/被撤销/无效 token 返回 401。
- 响应：`{kind, state, user_id, username, token: {id, name, scopes[], repos,
  refs, expires_at, created_at, last_used_at} | null}`；`repos`/`refs` 为
  `null` 表示无限制；`scopes` 为数组。不返回 token 明文。

### `GET /api/v1/orgs/{name}/access`

- 认证 + `repo:read`（走现有 PAT scope/allow-list 中间件）；私有组织不可读时
  与不存在组织同样 404；不返回其他成员或不可读仓库。
- 响应：`organization{name,visibility}`、`request{authorized, required_scope,
  credential, scopes, repo_restricted, repos}`、`membership{is_member, role}`、
  `access{can_read_org, can_admin_org}`、`repositories[{name, full_name,
  visibility, archived, can_read, can_write, can_admin}]`。

### 旧版本行为

- 旧 IronForge 没有这两个路由：`auth status` 报告 unknown（依据
  `http-probe`/`local-config`）；`auth refresh` 无法验证约束时失败关闭且不改
  本地凭据；`auth status --org` 回退旧组织读取并明确标注 `unsupported`。
- OpenAPI：两个新路由已由服务端 `openapi.rs` 输出；`ifg` 固定快照尚未同步，
  暂在 `fixtures/openapi/uncovered.txt` 追加精确条目，待快照同步后移除。

## 5. 后续协议设计：组织级授权与可变 scope（未实现）

本轮不实现、不模拟可变 scope，不改 GPG/SSO/认证策略；当前固定
`repo`/`user`/`repo:read|collab|write` scope 不能被客户端“增减”并宣称成功。

目标：在组织范围内把“用户同意 + 授权范围 + 可撤销 + 可审计”独立建模，而不
复用或放宽现有 PAT scope 语义。

- **授权主体**：新增组织授权（organization grant）记录：
  `(id, org_id, user_id, client_id/user_agent, scopes[], repo_allowlist[],
  created_at, expires_at, revoked_at, approval_reference)`。授权只表达组织内
  上限；实际仓库权限仍是“用户权限 ∩ 组织授权 ∩ token scope”。
- **显式同意**：任何新增/扩大授权必须由用户在 Web UI 或设备流确认页看到
  diff（新增 scope、仓库集合、有效期）后明确批准；设备流确认记录 approval
  reference。CLI/后端不得默认扩大；token 只能请求自身现有 scope 的子集。
- **收窄**：客户端可请求不超过当前授权的子集（去掉 scope、缩小仓库 allow-list、
  缩短有效期），服务端立即生效并使更宽的派生会话失效；收窄无需再次同意，但需
  审计。任何需要扩大范围的请求生成新的待审批授权，而不是修改旧记录。
- **撤销**：组织管理员可撤销组织授权；用户可撤销自己的授权；撤销需同时使该
  授权派生的会话 JWT 失效（通过现有 token_version/会话守卫或授权版本号），
  并保留撤销记录；`auth status` 应显示 `revoked_at`/原因，`auth refresh` 不得
  用新 token 绕过已撤销的组织授权。
- **审计**：记录授权创建/收窄/扩大申请/批准/拒绝/撤销事件（操作者、目标用户、
  组织、client、scope 与仓库 diff、approval reference、时间、来源 IP），只读
  查询暴露给组织管理员；不记录 token 明文。
- **兼容/迁移**：现有 `access_tokens.scopes`、`repo_allowlist`、
  `ref_allowlist` 保持语义不变；组织授权作为独立表与校验层（后续需按
  `.ai/guardrails.md` 迁移审批流程单独立项确认）。新增 scope 值需服务端
  `pat_scope` 与 `route_meta` 显式声明并补路由元数据漂移测试。
- **当前接口边界**：`GET /orgs/{name}/access` 仅报告现状，不签发授权；
  `request.repo_restricted` 等字段为未来授权诊断预留语义，但本轮不返回任何
  可写组织范围结论。

## 6. 测试与接入

- CLI 单元/集成：`cargo test --locked -p ifg --test p2_auth_refresh`
  （14 个用例：状态、过期/撤销/拒绝/断网/旧服务端、refresh 成功/拒绝/超时/
  设备流/多实例多账号/写入失败/旧配置）。
- ifg-client：`cargo test --locked -p ifg-client --test auth_metadata`（3 个）。
- IronForge：`cargo test --locked -p rg-http --test p2_auth_refresh_tests`（3 个）。
- 真实 E2E：`tests/e2e/tests/p2_auth_refresh.rs`（2 个 `#[ignore]` 用例）。在
  一次性隔离实例上显式设置：

```sh
export IFG_E2E_URL=http://127.0.0.1:<port>        # 主实例（必需）
export IFG_E2E_URL_2=http://127.0.0.1:<port2>     # 第二实例（可选，验证跨实例隔离）
export CARGO_BIN_EXE_ifg=/path/to/ifg-worktree/target/debug/ifg
unset IRONFORGE_PAT IRONFORGE_URL
cargo test --locked -p ifg-e2e --test p2_auth_refresh -- --ignored --nocapture
```

本地快速起隔离实例（无 Docker 时）：

```sh
tmp=$(mktemp -d)
mkdir -p "$tmp/repos"
target/debug/ironforge serve --repo-root "$tmp/repos" \
  --http-addr 127.0.0.1:<port> --ssh-addr 127.0.0.1:<other-port> \
  --db-url "sqlite://$tmp/if.db?mode=rwc" \
  --jwt-secret "$(openssl rand -hex 32)"
```

E2E 覆盖：真实注册/创建 PAT、真实登录、status 元数据、PAT stdin 重新授权且
旧 token 服务端仍有效、受限 PAT 登录与同限制刷新、拒绝放宽、组织访问诊断
（成员/非成员可见性）、真实设备授权成功与拒绝、旧配置无记录仍可读实时元数据、
断网状态。第二实例可选跳过并打印跳过原因。
