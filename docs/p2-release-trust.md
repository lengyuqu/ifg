# P2 B 组 · Release 默认版本与签发证明

> 状态：设计中（实现与验收记录随后补全）

## 目标与边界

- 让用户明确选择仓库的默认稳定版，同时不改变未指定时的原稳定版排序与跨页选择。
- 让下载的制品可以被本地信任的发布者公钥验证；服务端永不接触私钥，也永远不替客户端决定“信任”。
- 严格区分：内容摘要（同源清单）、远端/本地字节、签名有效性、发布者信任、构建来源。
- 发布者签名只证明“持有受信私钥者签署了该清单”，**不等于**已验证的 CI 构建来源。

## 1. 显式 latest 标记生命周期

- 存储：`releases.latest_repo_id BIGINT NULL`，非空时等于仓库 id；唯一索引 `uq_releases_latest_repo_id`，三库都允许多个 NULL，从而每仓最多一个显式默认稳定版。
- 设置：`release create --latest` 或 `release edit TAG --latest`；只允许已发布稳定版（非草稿、非预发布），否则 400。
- 取消：`release edit TAG --latest=false`；恢复自动选择（不再有显式标记）。
- 回退规则：显式默认版被清除、删除，或转为草稿/预发布（服务端自动清标记）后，回退到“全部已发布稳定版按 `(created_at, id)` 取最大”的原排序；不自动改选另一个版本。
- 并发：设置/清除在事务中先锁仓库行，再清理旧标记并写入新标记，唯一索引兜底；结果始终至多一个标记。
- 旧服务端：`is_latest` 为未知字段会被忽略。客户端在 create/edit 请求要求修改 latest 时核对响应 `is_latest`，不一致则返回非零，不把“静默忽略”报成成功。
- 不改变扩展/Skill 默认选版策略（D 组范围）。

## 2. 清单与待签字节（manifest v1）

- 规范：`ifg release manifest [TAG] [--output F] [--tbs-output F]`。
- 清单对象字段顺序固定：
  `schema`（`ironforge.release-manifest.v1`）、`instance`（规范 origin：`scheme://host[:port]`）、`repository_id`（稳定仓库 ID）、`release_id`、`tag_name`、`target_commitish`（必须为 40/64 位十六进制固定提交）、`assets`（按 `id` 升序；每项 `id`/`filename`/`size`/`sha256`）。
- 待签字节：`b"ironforge.release-manifest.v1\n"` + 上述对象的紧凑 JSON（无空白，键序固定）。`manifest_sha256` = 对待签字节的 SHA-256 十六进制。
- 清单缺少固定提交或任一资产缺少合法 SHA-256 时拒绝导出/提交。
- 签名算法：Ed25519（RFC 8032），对完整待签字节直接签名；外部工具（OpenSSL 3 等）可生成/验证。
- 提交：`ifg release attest TAG --manifest FILE --public-key-file FILE --signature-file FILE`，服务端校验清单仍与当前 release 及资产完全一致，并用提交的公钥验证签名，然后存快照（不存私钥）。
- 信任来源：本地 `--trust-file`（TOML v1，`[[publisher]] name = ..., public_key = ...`）；服务端返回的公钥只在同时出现在本地信任文件时才算受信。
- 轮换：可配置多个发布者公钥；新增新钥并签发新证明即可，旧钥从信任文件移除后其证明变为“签名有效但不可信”。同一清单同一公钥重复提交相同签名幂等，不同签名 409。
- 失败语义：清单变化（上传/覆盖/删除资产、标签或目标提交变化）后旧证明保留可审计但 `current=false`；客户端验真重算当前清单，旧证明归为 `stale`，严格模式失败。

## 3. 验真与严格模式

- `release verify` / `release verify-asset` 新增 `--attestation`、`--require-attestation`、`--trust-file`。
- 默认不传新开关时保持旧行为：`attestation` 字段与 `publisher_trust: "unverified"` 不变，不发起证明查询；新增 `publisher_proof.status = "not_checked"`。
- 显式检查时分别报告：
  - 内容摘要：`content_digest`（清单内 SHA-256 与资产记录一致）
  - 远端字节：`remote_content`（`not_checked` / `verified` / `failed` / `no_assets`）
  - 签名有效性：`signature_validity`（`valid` / `invalid` / `none` / `not_checked`）
  - 发布者信任：`publisher_trust` 与 `publisher_proof.publisher_trust`（`trusted` / `untrusted` / `unverified` / `not_checked`）
  - 构建来源：`build_provenance.status = "not_attested"`
  - 证明状态：`publisher_proof.status` 取 `not_checked` / `unsupported` / `unsigned` / `invalid_signature` / `untrusted_key` / `stale` / `verified` / `manifest_unavailable` / `error`。
- 严格模式 `--require-attestation` 隐含检查；缺证据（旧端不支持、未签名、签名不合法、未受信、过期）时返回非零并写入 `failures`。非严格 `--attestation` 只报告不改变退出码。
- 验真只读：不调用下载计数接口。

## 4. 接口与数据

- 服务端新增：
  - `GET /api/v1/repos/{owner}/{name}/releases/{release_id}/attestations`（仓库读权限）
  - `POST .../attestations`（仓库写权限，归档仓库拒绝）
- 表：`release_attestations(id, repo_id, release_id, manifest_sha256, manifest_json, algorithm, public_key, signature, submitted_by, created_at)` + 唯一 `(release_id, manifest_sha256, public_key)`。
- 迁移：`m20261224_140001_add_release_latest_marker`、`m20261224_140002_create_release_attestations`（均已获本轮新增迁移确认，不修改既有迁移）。
- 保留上一轮资产存储键、按 ID 消歧、条件替换与下载计数语义。

## 5. 兼容与限制

- 旧服务端：未知 `is_latest` 被忽略由客户端检测报错；证明接口 404 报告 `unsupported`，默认验真仍成功；严格模式失败。
- 仓库改名/转移不改变稳定 `repository_id`，已签清单身份延续；实例 origin 不同或仓库 ID 不同的清单拒绝/归为 stale。
- 不声称验证 CI 构建来源；没有 CI provenance 签名链。
- 旧证明在内容恢复为完全相同的资产集合（同 ID/大小/摘要）时重新 `current=true`，因为密码学上仍覆盖同一字节。
