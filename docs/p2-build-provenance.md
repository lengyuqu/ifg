# CI 制品与 Release 构建来源

IronForge v1 构建证明绑定一次 CI 作业上传的字节，以及发布者选定的 Release 资产。签发者是实例运营方配置的 Ed25519 密钥。ifg 使用本机配置的公钥，独立验证签名、当前标签对象和实际字节。证明的含义限于指定流水线尝试和作业成功、该作业上传的字节与 Release 资产一致。它不提供可重现构建、Runner 远程认证或第三方认证。

| 证据 | 验证对象 |
| --- | --- |
| CI OIDC | 短时作业身份、audience 和执行尝试 |
| 内容 SHA-256 | 下载或本地文件的字节与 Release 资产记录是否一致 |
| 发布者证明 | 发布者对 Release 清单的签名和本地公钥信任 |
| 构建证明 | 实例签名的 CI 来源、Release 资产绑定和实际字节 |

## 使用流程

实例管理员在 IronForge 配置文件设置规范的 `external_url`，并通过 `IRONFORGE_BUILD_PROVENANCE_SIGNING_KEY_FILE` 指定只供服务读取的 Ed25519 PKCS#8 PEM 文件。公钥由管理员通过独立可信渠道分发，例如对部署端公钥指纹做审核后的配置库更新。管理员保管私钥，工作流和 ifg 都无需读取它。验证当前标签时，ifg 使用所连接实例报告的 Git 标签对象与签名中记录的对象比对。

内置和外部 Runner 的作业通过同一 HTTP 接口上传，v1 接口单次接收最多 2 MiB。将下列片段放入仓库中的构建脚本，再用工作流步骤 `run: sh build-provenance.sh` 调用。这样也适用于内联脚本有长度限制的 MySQL 安装。脚本需要 `curl` 和 `jq`。使用受信 Runner 镜像中的工具，并关闭 shell 的命令跟踪。

```sh
set -eu
make bundle.bin
proof_token=$(curl --fail --silent --show-error \
  --oauth2-bearer "$CI_JOB_TOKEN" \
  "$CI_OIDC_TOKEN_URL?audience=ironforge:artifact-upload:v1" | jq -er .value)
curl --fail --silent --show-error --oauth2-bearer "$proof_token" \
  -H 'X-Artifact-Name: bundle.bin' \
  -H 'Content-Type: application/octet-stream' \
  --data-binary @bundle.bin \
  "${CI_OIDC_TOKEN_URL%/oidc/token}/provenance/artifacts"
unset proof_token
```

等待流水线成功后执行以下命令。示例假定 `v1.0.0` Git 标签已存在，并指向这次构建的提交。使用明确的流水线、制品和 Release 资产 ID，同名制品可来自不同尝试或仓库。

```sh
ifg -R OWNER/REPO --no-input --json ci artifact provenance "$artifact_id"
ifg -R OWNER/REPO ci download "$pipeline_id" "$artifact_id" --dir ./out
ifg -R OWNER/REPO release create v1.0.0 --verify-tag ./out/bundle.bin
ifg -R OWNER/REPO --json release view v1.0.0
ifg -R OWNER/REPO --no-input --json release bind-provenance v1.0.0 \
  --asset-id "$asset_id" --artifact-id "$artifact_id"
ifg -R OWNER/REPO --json release provenance v1.0.0 --asset-id "$asset_id"
```

选择版本时，可省略来源查询和验证中的标签以使用显式默认稳定 Release 或最新稳定 Release。版本选择完成后，验证使用该 Release 的固定提交和 Git 标签当前的标签对象。

## 配置本地信任并验证

为实例签发者准备独立的 `build-trust.toml`。公钥为原始 32 字节 Ed25519 公钥的 Base64，`issuer` 为实例规范 URL。轮换期间追加第二个 `[[signer]]` 条目。移除旧公钥后，相应历史签名报告 `untrusted`。

```toml
version = 1

[[signer]]
issuer = "https://forge.example"
public_key = "<从独立可信渠道拿到的 Base64 公钥>"
```

```sh
ifg -R OWNER/REPO --no-input --json release verify v1.0.0 \
  --require-provenance --provenance-trust-file ./build-trust.toml
ifg -R OWNER/REPO release download v1.0.0 --asset-id "$asset_id" --output ./bundle.bin
ifg -R OWNER/REPO --no-input --json release verify-asset --tag v1.0.0 \
  --asset-id "$asset_id" --require-provenance \
  --provenance-trust-file ./build-trust.toml ./bundle.bin
```

`release verify` 的构建证明检查会读取所有资产的实际下载内容。`verify-asset` 校验指定本地文件。仅指定 `--provenance-trust-file` 时，构建证明结果写入报告，原有完整性检查决定退出状态。`--require-provenance` 还要求所有选中资产的构建证明为 `verified`。可同用 `--require-attestation --trust-file PUBLISHER.toml`，两个信任配置各管自己的签发者。

| `build_provenance.status` | 含义 |
| --- | --- |
| `verified` | 本地信任、签名、Release 绑定、当前标签和资产内容均通过 |
| `not_attested` | 当前资产无构建证明，或 Release 没有资产 |
| `untrusted` | 本机缺少该实例和签发密钥的信任配置 |
| `stale` | 目前的 Release、资产、标签对象或目标与签名记录不同 |
| `content_mismatch` | 实际字节数或 SHA-256 与签名记录不同 |
| `invalid_signature` | 证明格式或签名错误 |
| `unavailable` | 服务、标签或待验证字节当前无法读取 |
| `unsupported` | 服务端缺少 v1 能力 |

严格验证的失败报告仍写入 stdout，退出码为 1。命令用法错误、鉴权失败和对象不存在沿用 ifg 的退出码。支持 `--json`、`--fields`、`--jq`、`--jsonl` 和 `--no-input`。旧端在绑定写入前因能力检查失败。

## 生命周期和权限

查询使用仓库读取授权。绑定使用仓库写入授权及 PAT 约束，并比对同仓库来源、固定提交、标签对象与实际存储字节。签名记录包含实例、稳定仓库 ID、工作流路径及版本、流水线、尝试、作业、提交、ref、制品 ID、名称、大小、SHA-256、签发时间和 Release 资产绑定。短时 OIDC token 仅用于上传时验证，长期记录只保留身份所关联的调度信息。

普通制品上传和手工 Release 资产仍可使用。手工资产符合相同字节且经授权绑定之后才获得构建证明。新的同名资产有独立 ID，替换后的资产需要重新绑定。相同资产和制品 ID 重复提交为幂等操作。标签移动、重建为不同标签对象或 Release 目标改变会使关联失效。恢复完全相同的标签对象和发布目标可恢复当前匹配。

已绑定资产保留签发时的证据，后续清理 CI 制品不会使它失效。制品过期、被删除、来源不可定位、当前尝试未成功或与上传时的尝试不符时，无法签发新绑定。历史记录可在清理前导出保存。替换或删除 Release 资产会清理该资产的服务端绑定。

## 隔离验收

从对应 IronForge 提交的干净 Git 归档构建镜像，在独立回环端口启动测试实例，给它生成测试签发密钥，核对 `build_commit` 和 `build_dirty=false`。在受控容器内执行作业，禁止挂载宿主工作区和 Docker 套接字。

```sh
unset IFG_E2E_PAT IRONFORGE_PAT IRONFORGE_URL IRONFORGE_IDEMPOTENCY_KEY
export CARGO_BIN_EXE_ifg="/absolute/path/to/ifg/target/debug/ifg"
export IFG_E2E_URL="http://127.0.0.1:$test_port"
export IFG_E2E_BUILD_COMMIT="$ironforge_commit"
export IFG_E2E_PROVENANCE_TRUST_FILE="/absolute/path/to/temporary-build-trust.toml"
cargo test --locked -p ifg-e2e --test p2_build_provenance -- --ignored --nocapture --test-threads=1
```

`IFG_E2E_PROVENANCE_RUNNER` 可设为 `embedded` 或 `external`，要求来源归于指定 Runner 路径。重启、轮换和历史标签移动验收由隔离容器脚本设置 `IFG_E2E_PROVENANCE_CONTAINER`、`IFG_E2E_PROVENANCE_ROTATION_KEY_FILE` 和 `IFG_E2E_PROVENANCE_OVERLAP_TRUST_FILE`。容器操作只对带 `ifg.test=build-provenance-d` 且端口绑定匹配的测试容器启用。
