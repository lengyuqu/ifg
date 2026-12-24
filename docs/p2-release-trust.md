# P2 B 组 · Release 默认版本与签发证明

> 状态：实现与本地测试完成（真实 E2E 结果见文末）｜仓库：ifg（CLI + ifg-client）+ IronForge（API/DB）

## 1. 功能范围

1. **显式默认稳定版**：`release create --latest`、`release edit TAG --latest` / `--latest=false`；每仓最多一个，只允许已发布稳定版，清除/删除/转草稿/转预发布后回退到原“最新已发布稳定版”排序。
2. **版本化清单 + 独立签名**：`release manifest` 导出 `ironforge.release-manifest.v1` 与精确待签字节；外部工具（OpenSSL 等）用 Ed25519 本地签名；`release attest` 提交公钥/签名；`release attestations` 查看。
3. **本地信任与严格验证**：`--trust-file` 显式受信公钥；`release verify` / `verify-asset` 的 `--attestation`、`--require-attestation` 分别报告内容摘要、远端/本地字节、签名有效性、发布者信任、构建来源。
4. **清单变化即失效**：资产上传/覆盖/删除、标签或目标提交变化后旧证明保留可审计但 `current=false`；严格验证归为 `stale` 并失败。
5. 不改扩展/Skill 默认选版策略（D 组范围）；不改变上一轮制品存储键、按 ID 消歧、条件替换与下载计数语义。

## 2. 命令、权限与可写性

| 命令 | 读/写 | 最低服务端权限 | 说明 |
|---|---|---|---|
| `ifg release create TAG --latest` | 写 | 仓库写 | 仅已发布稳定版；与 `--draft`/`--prerelease` 冲突（退出 2）。响应未反映 `is_latest:true`（旧服务端忽略）→ 退出 1。 |
| `ifg release edit TAG --latest` / `--latest=false` | 写 | 仓库写 | 置位 / 清除恢复自动选择；省略保持原标记。响应不一致 → 退出 1。 |
| `ifg release manifest [TAG] [--output F] [--tbs-output F]` | 读 | 仓库读（公开仓匿名可读） | 恒输出信封 JSON；只读，不增加下载计数。 |
| `ifg release attest TAG --manifest F (--public-key B64\|--public-key-file F) --signature-file F` | 写 | 仓库写（归档仓库拒绝） | 本地先验签；`POST /releases/{id}/attestations`；同键同签名重试幂等。 |
| `ifg release attestations [TAG]` | 读 | 仓库读 | 列出存储证明并本地计算签名有效性与当前清单匹配。 |
| `ifg release verify [TAG] [--remote] [--attestation] [--require-attestation] [--trust-file F]` | 读 | 仓库读 | 默认保持旧行为；严格模式缺证据退出非零；不增加下载计数。 |
| `ifg release verify-asset [TAG] FILE... [--tag TAG] [--asset-id ID] [--attestation] [--require-attestation] [--trust-file F]` | 读 | 仓库读 | 同上，校验本地文件摘要 + （可选）发布者证明。 |

- `--trust-file` 需要同时给出 `--attestation` 或 `--require-attestation`（否则使用错误退出 2）。
- 省略 `TAG` 的 `view` / `download` / `verify` / `verify-asset` / `manifest` / `attestations` 统一使用同一选择函数：先在已发布稳定版中找 `is_latest:true`，没有则按 `(created_at, id)` 取最大；草稿/预发布即使带 `is_latest` 也被忽略。
- 退出码：`0` 成功；`1` 一般错误/严格验证失败/旧服务端忽略 latest；`2` 用法错误；`4` 认证/权限；`8` 资源不存在或旧服务端无该路由。

## 3. 完整签名示例（OpenSSL 3+，本地离线私钥）

```bash
# 1) 生成临时发布密钥（真实发布时请使用已有受管密钥，勿放仓库）
openssl genpkey -algorithm ED25519 -out publisher.pem
openssl pkey -in publisher.pem -pubout -outform DER | tail -c 32 | base64 > publisher.pub

# 2) 导出清单与精确待签字节
ifg release manifest v2.0.0 \
  --output manifest.json \
  --tbs-output manifest.tbs --json

# 3) 用外部工具签名（原始 64 字节 Ed25519 签名）
openssl pkeyutl -sign -rawin -inkey publisher.pem \
  -in manifest.tbs -out signature.bin

# 4) 提交独立签名（CLI 本地先验签，再上传公钥与签名；不含私钥）
ifg release attest v2.0.0 \
  --manifest manifest.json \
  --public-key-file publisher.pub \
  --signature-file signature.bin --json

# 5) 本地信任配置（TOML v1）
cat > release-trust.toml <<EOF
version = 1
[[publisher]]
name = "release-bot"
public_key = "$(cat publisher.pub)"
EOF

# 6) 严格验真：必须存在由受信公钥签署且覆盖当前清单的证明
ifg release verify v2.0.0 \
  --attestation \
  --require-attestation \
  --trust-file release-trust.toml --json

# 7) 查看存储证明（只读，trust 恒为 not_evaluated）
ifg release attestations v2.0.0 --json
```

## 4. 清单 v1 与精确待签字节

清单对象（字段声明顺序固定）：

```json
{
  "schema": "ironforge.release-manifest.v1",
  "instance": "https://forge.example",
  "repository_id": 7,
  "release_id": 5,
  "tag_name": "v2.0.0",
  "target_commitish": "0123456789abcdef0123456789abcdef01234567",
  "assets": [
    {"id": 8, "filename": "bundle.bin", "size": 23, "sha256": "<64 hex>"}
  ]
}
```

- `instance`：配置实例 URL 的规范 origin（小写 scheme/host、默认端口省略、丢弃 path/query/fragment）。
- `repository_id`：稳定仓库 ID（改名/转移不变）；`release_id`、`tag_name`、`target_commitish` 均与当前 release 精确一致；`target_commitish` 必须是 40 或 64 位十六进制固定提交，分支名/移动引用拒绝。
- `assets` 按 `id` 升序；每项必须带合法 SHA-256，缺摘要的历史资产拒绝导出/提交；同名资产用 ID 区分。
- **待签字节** = ASCII `ironforge.release-manifest.v1\n` + 上述对象的紧凑 JSON（无空白、键序即上面声明顺序、资产已按 id 排序）。
- `manifest_sha256` = 待签字节的 SHA-256（64 位小写十六进制）。
- `release manifest` 信封：`{"schema":"ironforge.release-manifest-envelope.v1","manifest":{…},"manifest_sha256":"…","signing_input_base64":"…"}`；`--output` 写规范清单 JSON，`--tbs-output` 写精确待签字节。
- 签名算法仅 `ed25519`；公钥为原始 32 字节、base64 文本（44 字符）或 64 位十六进制；签名为原始 64 字节、base64 文本（88 字符）或 128 位十六进制；提交给服务端统一存标准 base64。

## 5. 显式 latest 生命周期与并发

- 存储：`releases.latest_repo_id BIGINT NULL`，非空即该仓库 id；唯一索引 `uq_releases_latest_repo_id` 三库均允许多个 NULL、拒绝同仓第二个非空值。
- 事务：`create/update` 在事务内先对 `repositories` 行加写锁（SQLite 写锁 / PG/MySQL 行锁），再清旧标记并写入新标记；并发设置串行化，最终始终恰好一个标记（测试覆盖 6 并发）。
- 拒绝：草稿/预发布设置 `is_latest:true` 返回 400；创建时 `is_latest:true` 配 draft/prerelease 返回 400。
- 回退规则：显式标记被清除、release 被删除、或被 PATCH 成草稿/预发布时服务端清空标记；之后默认选择走原自动排序（最新已发布稳定版），不会自动改选另一个版本。转回稳定版也不会自动恢复旧标记。
- 旧服务端：未知字段 `is_latest` 被忽略；客户端在请求了 `--latest`/`--latest=false` 后核对响应的 `is_latest`，不一致返回 1（create 可能已在无标记状态下创建，不会谎报成功）。

## 6. 证明模型、信任与失败语义

- 服务端新增：
  - `GET /api/v1/repos/{owner}/{name}/releases/{release_id}/attestations`（仓库读；私库需读权限）
  - `POST /api/v1/repos/{owner}/{name}/releases/{release_id}/attestations`（仓库写；归档仓库拒绝；cookie 会话或 PAT）
- 表 `release_attestations`：`id, repo_id, release_id, manifest_sha256, manifest_json, algorithm, public_key, signature, submitted_by, created_at`；唯一 `(release_id, manifest_sha256, public_key)`。
- 提交校验：算法/公钥/签名格式；清单版本与固定提交；清单与当前 release 身份及资产集合完全一致（否则 409）；Ed25519 签名对规范待签字节有效（否则 400）。同一公钥对同一清单重复提交相同签名返回 200 且同一 id；同公钥同清单不同签名 409；不同公钥可各自追加一条。服务端不接收私钥，返回对象 `trust` 恒为 `not_evaluated`，从不声称发布者可信。
- 信任来源仅本地 `--trust-file`（可配置多个 `[[publisher]]`）；不在信任文件中的公钥即使签名有效也归为 `untrusted_key`。轮换方式：信任文件同时配置新旧公钥或替换为新公钥并重新签名；移除旧公钥后其旧证明变为不受信。
- 清单变化：资产覆盖产生新资产 id（或删除/上传改变集合）、或 release 标签/目标提交变化后，旧证明行保留但 `current=false`；客户端在 `verify --attestation` 时重新构建当前清单并比对已签名清单，归为 `stale`。同名同内容重试不改变清单，证明继续有效。
- `verify` 报告字段：
  - `content_digest`：`status:"verified"|"failed"`、`asset_count`、`missing_digest_count`
  - `remote_content`：`status:"not_checked"|"verified"|"failed"|"no_assets"`，逐件字节校验（`--remote`）
  - `signature_validity`：`valid|invalid|none|not_checked`
  - `publisher_trust`：`trusted|untrusted|unverified|not_checked`（顶层兼容旧值；默认不带 `--attestation` 时保持 `unverified`）
  - `build_provenance`：`{status:"not_attested", verified:false, detail:…}` — 发布者签名不是已验证 CI 构建来源
  - `publisher_proof`：`status` 取 `not_checked|unsupported|unsigned|invalid_signature|untrusted_key|stale|verified|manifest_unavailable|error`，含 `checked`、`required`、`records`（逐条 `signature_valid`、`matches_current_manifest`、`signer.key_fingerprint/publisher/trusted`）、`trusted_publishers`、`trust_configured`、`live_manifest_sha256`、`detail`
  - `attestation`：旧字段；未要求检查时保持 `{"status":"unsupported","provided":false,...}`，显式检查时反映新状态。
- 默认 `release verify` / `verify-asset` 不传新开关：不请求证明接口，保持旧字段与退出码；`publisher_proof.status:"not_checked"`、`signature_validity:"not_checked"`。
- `--attestation`：请求并报告签名有效性/信任/过期，但证明问题不加入 `failures`、不改变退出码。
- `--require-attestation`：隐含检查；`status != verified` 时向 `failures` 追加 `attestation_unsupported|attestation_unsigned|attestation_untrusted_key|attestation_invalid_signature|attestation_stale|attestation_unavailable|attestation_error`，报告 `status:"failed"` 并退出非零。
- 旧服务端（无证明接口）：`--attestation` 报 `unsupported`；默认仍成功；严格模式失败 `attestation_unsupported`。
- 跨仓/跨实例：清单绑定 `repository_id`、`release_id`、`instance`；跨仓提交 409；跨实例/不同仓库验证时当前清单不同，归为 `stale`。改名或转移后 `repository_id` 不变，证明继续 `verified`。
- 只读验真：`manifest`、`attestations`、`verify`、`verify-asset` 均不调用下载接口，不增加下载计数。

## 7. 数据库迁移与兼容

- `m20261224_140001_add_release_latest_marker`：`releases.latest_repo_id` + 唯一索引；`down` 在存在标记时拒绝（先清除），无标记时可回退。
- `m20261224_140002_create_release_attestations`：新表 + 唯一/普通索引；`down` 删除表。
- 未修改任何既有迁移。删除 release 时同事务删除其证明行。
- 依赖变更：ifg 新增 `base64 = "0.23"`、`ed25519-dalek = "3.0"`；IronForge 无新增运行依赖（`ed25519-dalek` 已在 workspace，仅给 rg-http 测试加 dev-dependency）。锁文件最小变更。
- 迁移测试：SQLite/PostgreSQL/MySQL 隔离库升级、`down/up`、重启与并发验证结果见交接记录；迁移单元测试使用显式迁移名定位，不假设最后一条。

## 8. 验证与 E2E 接入说明

- 单元/契约/集成：
  - `cargo test -p ifg --test p2_release_trust`（9 个 CLI mock 回归）
  - `cargo test -p rg-http --test http_packages release_trust_tests`（服务端生命周期/并发/权限/幂等/失效/改名/删除）
  - `cargo test -p rg-db --lib m20261224_140`
  - `cargo test -p ifg-client --test contract`
- 真实 E2E 入口：`tests/e2e/tests/p2_release_trust.rs`（`#[ignore]`，独立入口，未修改公共 e2e 分发脚本 `scripts/e2e.sh` / `scripts/e2e-docker.sh`）。将来主控接入 `--release-trust` 时：
  - 在 `scripts/e2e-docker.sh` 场景白名单与 `scripts/e2e.sh` 分支增加 `--release-trust` → `cargo test -p ifg-e2e --test p2_release_trust --locked -- --ignored --nocapture`（本组未修改该公共脚本）。
  - 临时 Docker 启动示例（一次性容器、随机回环端口、临时 HOME、临时账号；不在脚本中固化容器名）：

```bash
sha=$(git -C <ironforge-worktree> rev-parse HEAD)
git -C <ironforge-worktree> archive "$sha" | docker build \
  --build-arg IRONFORGE_BUILD_COMMIT="$sha" \
  --build-arg IRONFORGE_BUILD_DIRTY=false \
  -t ironforge:ifg-p2-release-trust-${sha:0:12} -
tmp=$(mktemp -d); printf 'IRONFORGE_JWT_SECRET=%s\n' "$(openssl rand -hex 32)" > "$tmp/env"
c=$(docker run -d -p 127.0.0.1::8080 --env-file "$tmp/env" \
  --tmpfs /data:rw,exec,mode=1777 \
  ironforge:ifg-p2-release-trust-${sha:0:12})
port=$(docker port "$c" 8080/tcp | sed -n 's/^127\.0\.0\.1://p')
IFG_E2E_URL="http://127.0.0.1:$port" CARGO_BIN_EXE_ifg="$PWD/target/debug/ifg" \
  cargo test --locked -p ifg-e2e --test p2_release_trust -- --ignored --nocapture
docker rm -f "$c"; rm -rf "$tmp"
```

- 临时镜像信息与测试结果在交接记录中给出；临时镜像仅用于本轮隔离验收，不发布。
- OpenAPI 过渡豁免：`fixtures/openapi/uncovered.txt` 新增两条带注释的
  `GET/POST /repos/{owner}/{name}/releases/{release_id}/attestations`（固定 v0.7.0 快照尚未包含新服务端路由；待基线镜像/快照重建时移除）。已在本组运行实例的 `/api/v1/openapi.json` 中确认两条路径存在。

## 9. 已知限制

- 发布者签名不证明构建来源/CI 身份；`build_provenance` 恒为 `not_attested`。
- 当前 release API 不提供改标签或改目标提交接口；清单已绑定 `tag_name`/`target_commitish`，一旦未来新增修改路径会因清单不匹配使旧证明失效（测试通过直接改库验证）。
- 敏感场景下 `--trust-file` 内容需由用户自行保护；CLI 不读取系统密钥链。
- 旧服务端不支持显式 latest 证明接口时：latest 写入会被检测为失败，证明验证降级为 `unsupported`（严格模式失败）。

## 10. 本轮验收记录（2026-12-24）

- 基线：ifg `4d94423270a574c0ddc3a383b33275e2487c4bce`；IronForge `972f46af1d3a8c7176a97aaf11c8e31680452078`（均与 `github/main` 一致）。
- 工作树/分支：两仓均使用 `codex/p2-release-trust`（独立工作树 `/Users/yuqu/.codex/worktrees/ifg-p2-release-trust/{ifg,ironforge}`），未改动主工作区。
- 自动检查：
  - ifg：`bash scripts/check.sh` 全通过（fmt、clippy `-D warnings`、man 生成检查、release packaging、`cargo test --workspace --locked`、audit 跳过/无新告警、ifg-client 依赖边界）。
  - IronForge：`bash scripts/check.sh --full` 全通过（文档检查、fmt、clippy、workspace + doctest，373s）。
- 专项测试：
  - `cargo test -p ifg --test p2_release_trust`：9 passed（显式 latest 选择/旧端拒绝、manifest 导出/拒绝对非固定提交/缺摘要、外部签名提交与本地拒签、attestations 查看、verify 默认兼容/严格/未知公钥/未签名/旧端 404 与 HTML 回退/无效签名/过期/跨实例、verify-asset 严格模式、信任文件校验）。
  - `cargo test -p rg-http --test http_packages release_trust_tests`：SQLite、PostgreSQL 17、MySQL 8 各 4 passed（生命周期/回退/校验、6 并发 latest 唯一、鉴权/幂等重试/无效签名/400/409/清单变更与改名/私有库读权限、跨仓拒绝与删除清理）。
  - `cargo test -p rg-db --test release_trust_migration -- --ignored`：SQLite 文件、PostgreSQL 17、MySQL 8 各 1 passed（从本组迁移之前升级、列/表与旧数据保留、唯一索引约束、显式 down/up、重连重启、8 并发同身份仅 1 条成功）。
  - `cargo test -p ifg-client --test contract` 通过（两条新路由登记在 `fixtures/openapi/uncovered.txt` 并带本组注释）。
- 真实隔离容器 E2E：
  - 临时镜像：`ironforge:ifg-p2-release-trust-59116f8f37a0`，镜像 ID `sha256:d3506c8a487c3974115b83f319be7e693aa0266929ad21414f532aead45bef5b`；来自干净提交 `59116f8f37a0aa6464b8dc8721bccbf8a6ae6da6`（`IRONFORGE_BUILD_COMMIT` 同上、`IRONFORGE_BUILD_DIRTY=false`）；能力接口回报 `build_commit=59116f8f37a0aa6464b8dc8721bccbf8a6ae6da6`、`build_dirty=false`、`server_version=0.7.0`。
  - 运行镜像的 `/api-docs/openapi.json` 已确认 `/repos/{owner}/{name}/releases/{release_id}/attestations` 同时存在 `get` 与 `post`。
  - `IFG_E2E_URL=<一次性容器> CARGO_BIN_EXE_ifg=<worktree>/target/debug/ifg cargo test --locked -p ifg-e2e --test p2_release_trust -- --ignored --nocapture`：1 passed（显式旧版置顶/下载/取消/降级/删除回退/6 并发、清单导出与外部 OpenSSL Ed25519 签名、未签名/严格失败/受信通过/未知公钥/跨仓拒绝/覆盖后旧证明过期/新证明重签、改名与转移后证明延续、只读验真不增下载计数）。
  - 回归上一轮：同一隔离方式运行 `cargo test --locked -p ifg-e2e --test p2_release_assets -- --ignored --nocapture`：2 passed（制品存储、条件替换、同重名/改名、下载校验与幂等重试不退化）。
  - 旧服务端（固定基线镜像 `ironforge:ifg-p1-972f46af1d3a`，ID `sha256:6120d840...`）：`release create/edit --latest` 退出 1 并明确提示旧服务端忽略；默认 `release verify` 成功并保持 `attestation.status=unsupported`、`publisher_proof.status=not_checked`、`publisher_trust=unverified`；`--attestation` 将 SPA HTML 回退识别为 `unsupported` 并退出 0；`--require-attestation` 退出 1，failure `attestation_unsupported`。
- 依赖/迁移：ifg 新增 `base64 0.23`、`ed25519-dalek 3.0`（仅本地验签/测试签名）；IronForge 运行依赖无新增，仅 rg-http dev-dependency 使用已有 workspace `ed25519-dalek`。迁移 `m20261224_140001_add_release_latest_marker`、`m20261224_140002_create_release_attestations`，独立命名避免与其它 P2 分支冲突。
- 未执行：未创建 PR、未合并、未推 main/CNB/标签/镜像、未修改部署配置、GitHub workflow 或公共 E2E 分发脚本；临时镜像只存在本机 Docker。
