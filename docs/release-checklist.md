# 发布验收清单

发布以 GitHub [`lengyuqu/ifg`](https://github.com/lengyuqu/ifg) 为准。记录工作区版本、候选提交 SHA、服务端构建提交和镜像 ID，以及对应的 GitHub Actions 日志。按实际结果标记通过、失败、跳过或未运行。

## 1. 开发基线

- [ ] 从 GitHub `main` 选定候选 SHA，确认本地验收使用该提交的干净检出。记录该 SHA 的 GitHub Actions `ci` 运行，确认 Linux `check` 的结果，记录可选的 Linux `e2e` 是否执行。日常 CI 暂停 macOS 和 Windows，候选打包仍覆盖全部发布平台。
- [ ] 用 `bash scripts/e2e-docker.sh` 验证固定服务端基线。GitHub `e2e` 未运行时，在干净检出本地执行。记录构建提交、镜像 ID 和测试结果，确认契约快照对应基线。镜像元数据缺失时记录来源及限制。
- [ ] 按本轮变更在隔离容器中验证固定基线尚未提供的新版接口。从可核对的提交构建或选用镜像，用 `IFG_E2E_IMAGE` 显式指定镜像，并记录新增命令的验收结果。涉及 fork 恢复或工作流时执行[对应专项](ci-e2e-runner.md#3-fork-恢复与工作流专项)。
- [ ] 按 [JSON 兼容契约](json-compatibility.md) 检查机器输出回归测试与服务端版本边界；1.x 不得无迁移方案引入列出的破坏性变更。

## 2. 候选打包与验收

本地运行 `bash scripts/release.sh`（Windows 加 `--windows`）时，可设置 `CARGO_TARGET_DIR` 隔离构建目录。脚本会保留 `dist/` 中其他版本的归档和验收记录。以本次生成的 `dist/SHA256SUMS` 为准，避免混入历史文件。

- [ ] 在 GitHub 手动运行 [release workflow](../.github/workflows/release.yml)，例如 `gh workflow run release.yml -R lengyuqu/ifg --ref main`。确认 `headSha` 与候选 SHA 一致，`unix`、`windows`、`checksums` 成功，`publish` 为 `skipped`。
- [ ] 下载 `candidate-<完整 SHA>`，核对 macOS 和 Linux 各两种架构的 tar.gz、Windows x86_64 ZIP 及合并的 `SHA256SUMS`。确认文件名与工作区版本一致，逐个校验哈希。
- [ ] 解包并运行 `ifg --version`，检查 man 页和基本命令。记录平台、架构、测试环境和结果。Windows 实机交互按 [Windows 验证清单](windows-verification.md) 逐项记录。

对已解包并核验校验和的本机候选文件，设置 `IFG_E2E_BINARY` 为可执行文件的绝对路径。例如在仓库根目录执行以下命令，日志应显示指定的候选文件。所有 Docker 专项均支持这个入口。未设置时沿用工作区构建。

```bash
IFG_E2E_BINARY="$PWD/dist/candidate/ifg" bash scripts/e2e-docker.sh --repo-merge-policy
```

## 3. 正式发布与交付

- [ ] 确认版本与拟发布的 `v*` tag 一致，tag 指向已验收的候选 SHA。若版本调整产生新提交，对新 SHA 重跑 CI 与候选验收。
- [ ] 正式发布时向 GitHub 推送 tag，核对触发的 `release` 运行及 `publish` 结果。检查 Release 的五个包、`SHA256SUMS`、发布说明与已知限制。
- [ ] 从 GitHub Release 下载产物，重新校验哈希并验证安装。更新 Homebrew tap 后检查下载、校验和安装。

- [ ] 以正式 Release 的五个归档和 `SHA256SUMS` 为准，分别更新 Homebrew 与 Scoop。回读渠道主分支，确认仓库内 `scoop-ifg/bucket/ifg.json` 与外部清单一致，记录各自的提交。若渠道同步中断，可以单独重试过期的渠道，不需要重建发布或移动标签。

在 ifg 根目录复验本地下载的正式发布件和两个渠道的检出文件。示例版本应替换为实际版本。脚本不会联网或写入清单。

```sh
python3 scripts/check-release-channels.py 0.17.0 ./release-assets \
  ../homebrew-ifg/Formula/ifg.rb ../scoop-ifg/bucket/ifg.json
```

## 审计策略

GitHub Actions 的 Linux `check` 在 PR 和 `main` push 上执行 `cargo-audit`，审计失败会使检查失败。合并前核对 PR 的检查结果，合并后核对 `main` 上候选 SHA 的检查结果。发布前若出现新的安全公告，重新执行审计。

## v0.17.0 发布验收（2026-12-31）

- [ifg v0.17.0](https://github.com/lengyuqu/ifg/releases/tag/v0.17.0) 指向 `a879229a4608b44992f249a2b0301774db3555ee`，配套 [IronForge v0.12.0](https://github.com/lengyuqu/ironforge/releases/tag/v0.12.0)。[主线 Linux 检查](https://github.com/lengyuqu/ifg/actions/runs/52800778354)通过，可选自托管 E2E 跳过。
- [候选包](https://github.com/lengyuqu/ifg/actions/runs/52798895040)对本地候选镜像通过 51 组 110 项 E2E。重新下载[正式发布件](https://github.com/lengyuqu/ifg/actions/runs/52819595044)，核对五个归档及校验文件的 GitHub 摘要、45 份手册和五平台版本。Windows 手册为 CRLF，未做完整的 Windows 桌面交互验证。
- 在 GHCR 镜像复验时，SQLite 上推送后立即索引默认分支可能出现数据库锁，导致 `--exact-search` 返回 HTTP 500。另 50 组通过。详见服务端发布说明。
- [Homebrew](https://github.com/lengyuqu/homebrew-ifg/commit/a72ab8e433d45cf47a95a21c60db6812fe063802) 在隔离的 macOS ARM64 前缀通过安装和 `brew test`。已核对 [Scoop](https://github.com/lengyuqu/scoop-ifg/commit/cc5b5605e6321b7cc0ef0e43f6fe66bc2d1ab0c8) 的正式 ZIP 和仓库内清单。

## v0.16.0 发布验收

- [ifg v0.16.0](https://github.com/lengyuqu/ifg/releases/tag/v0.16.0) 指向 `7dc02d5e5291746689ee985e2edeb032e7f21f99`，配套 [IronForge v0.11.0](https://github.com/lengyuqu/ironforge/releases/tag/v0.11.0)。
- [候选构建](https://github.com/lengyuqu/ifg/actions/runs/52139633171) 跳过发布。候选客户端对正式服务端镜像完成 42 组 94 项 E2E。已重新下载[正式构建](https://github.com/lengyuqu/ifg/actions/runs/52153468362)的五个归档及 SHA256SUMS，核对 GitHub 资产摘要、每包 44 份手册，并实跑 macOS ARM64 与两种 Linux 架构的版本和命令描述。
- [Homebrew](https://github.com/lengyuqu/homebrew-ifg/commit/08a35cbe26b89655f030b3e3bc90e1042d232e61) 已在独立前缀安装并通过 `brew test`，可执行文件与正式包一致。[Scoop](https://github.com/lengyuqu/scoop-ifg/commit/ddf592eec40162f8524928fcedc14d995f670908) 的地址及 SHA-256 与正式 Windows ZIP 一致，未在 Windows 桌面实装 Scoop。
- 已发布的 0.16.0 包在 `schema` 中遗漏部分业务版本参数，调用时请以对应命令的 `--help` 为准。后续主线已修复，未替换原发布件。

## v0.15.0 发布验收

- [ifg v0.15.0](https://github.com/lengyuqu/ifg/releases/tag/v0.15.0) 指向 `2aed6e9e5fc7fe6cfcb85f3c7c7d34202cdb2d27`，配套 [IronForge v0.10.0](https://github.com/lengyuqu/ironforge/releases/tag/v0.10.0) 指向 `ad4b47d80e9220a92dfe878c9f16fb440e92bda2`。
- [候选打包](https://github.com/lengyuqu/ifg/actions/runs/52071421402) 跳过发布，[正式构建](https://github.com/lengyuqu/ifg/actions/runs/52083222403) 发布五个归档和 SHA256SUMS。两批均下载并独立核验哈希、可执行文件和每包 44 份手册。Windows runner 验证了解压、版本和 schema，未在 Windows 桌面实装 Scoop。
- [GHCR 发布](https://github.com/lengyuqu/ironforge/actions/runs/52077230533) 的多架构摘要为 `sha256:d93aa41e791785b8ea4ad40e29eac654177ceeb5046fda36df3aa62800eef07b`。AMD64 和 ARM64 镜像自报构建提交与版本一致，认证 OpenAPI 快照共 434 条路径。解包后的候选和正式 ifg 都在该镜像上通过 34 组共 78 项 E2E。三库从 v0.9.0 升级并重启后保留历史数据。
- [Homebrew](https://github.com/lengyuqu/homebrew-ifg/commit/9c2588845d94325b2e829b99218fcd6a356e4cd8) 在隔离的 Apple Silicon 前缀完成安装和测试，二进制与正式包一致。[Scoop](https://github.com/lengyuqu/scoop-ifg/commit/871c68c6544d5c29f31a401499289459437c2a49) 的下载地址和 SHA-256 与正式 ZIP 匹配。

## v0.13.0 发布验收（2026-12-25）

- [ifg v0.13.0](https://github.com/lengyuqu/ifg/releases/tag/v0.13.0) 指向 `0108089aeb18d6bb62dcfb9c65ecf5a993f9db80`。[主线 Linux 检查](https://github.com/lengyuqu/ifg/actions/runs/51764705231) 通过，可选自托管 E2E 跳过。配套的 [IronForge v0.8.0](https://github.com/lengyuqu/ironforge/releases/tag/v0.8.0) 先发布，提交为 `0b1decd786120eb716df2e8aeb9c309f03953bda`。[镜像工作流](https://github.com/lengyuqu/ironforge/actions/runs/51769851736) 覆盖 Linux amd64 与 arm64。
- [候选](https://github.com/lengyuqu/ifg/actions/runs/51764721438) 跳过发布，[正式构建](https://github.com/lengyuqu/ifg/actions/runs/51774887270) 完成发布。分别下载两个批次的五个归档，逐包核对各自的 SHA256SUMS 与 44 份 man 页。macOS ARM64 解包实测 472 个帮助入口。Linux 两种架构在隔离容器运行版本、帮助及 schema。macOS Intel 与 Windows x86_64 在 GitHub runner 解包运行。
- PR 与候选包使用 [固定镜像](ci-e2e-runner.md)。正式包使用 GHCR 多架构摘要 `sha256:b8eb8c6b78c4cac4304a59f4880cbcc50a5a16be623f08ac483b6df3b9c933cd`。三轮各 18 组 44 项 E2E 全部通过。正式镜像认证 OpenAPI 与仓库快照一致。候选和正式包均完成设备授权、跨页默认版本选择、同名分支与标签、源码归档、签名验真和替换后旧证明失效检查。
- [Homebrew](https://github.com/lengyuqu/homebrew-ifg/commit/da9bfa8f2ebadd43b6054a242026d79986c180c1) 在隔离的 Apple Silicon 前缀安装并通过 `brew test`，二进制与正式包一致。[Scoop](https://github.com/lengyuqu/scoop-ifg/commit/b0769596ff275aadae9e7c3b30a86c58691d9d85) 清单与正式 ZIP 的 URL、SHA-256 一致。未在 Windows 桌面进行 Scoop 安装及交互验证。

## v0.12.0 发布验收（2026-12-24）

- [ifg v0.12.0](https://github.com/lengyuqu/ifg/releases/tag/v0.12.0) 指向 `9abad8a10a104ba904c1529482175bcf179e970c`。[主线 CI](https://github.com/lengyuqu/ifg/actions/runs/51361302462) 的 Linux、Windows 与固定基线 E2E 全部通过。服务端为 [IronForge v0.7.0](https://github.com/lengyuqu/ironforge/releases/tag/v0.7.0)，提交 `ad91bb170565f2a53b905451f2d4d9fd25b43db4`。
- [候选](https://github.com/lengyuqu/ifg/actions/runs/51361329861)和[正式版](https://github.com/lengyuqu/ifg/actions/runs/51378105906)各五个包，分别核对对应的 SHA256SUMS 和 43 份手册。macOS ARM64 实装复验 384 个帮助入口及浏览器授权，Linux 两种架构在容器验证版本及命令 schema，macOS Intel 和 Windows 由 GitHub 原生 runner 验证解包和运行。
- 两轮分别使用候选镜像和 GHCR 正式镜像，默认及九个专项各通过 28 项。正式镜像 OpenAPI 与 367 条路径的基线快照一致。SQLite 从 v0.6.0 的 119 条迁移升级至 121 条，重启后令牌、Git 内容、Issue、附件及新增关系可用。
- [Homebrew](https://github.com/lengyuqu/homebrew-ifg/commit/96da8c565c0f52c705d0afdd01ceef82530caadb) 在隔离的 Apple Silicon 前缀安装并通过 `brew test`，二进制与正式归档一致。[Scoop](https://github.com/lengyuqu/scoop-ifg/commit/01c9adc9432d859908da0fc1824cbd432a01f20d) 清单已核对正式 ZIP 地址和 SHA-256。未实测 Windows Scoop 安装、GUI 或 SmartScreen。

## v0.11.0 发布验收（2026-12-22）

- [v0.11.0](https://github.com/lengyuqu/ifg/releases/tag/v0.11.0) 指向 `6eb3b83ebc7e2a90a26e05b0867451a98fb57ab1`。[主线 CI](https://github.com/lengyuqu/ifg/actions/runs/50864213901) 的 Linux、Windows、固定基线 E2E 均成功。基线为 [IronForge v0.6.0](https://github.com/lengyuqu/ironforge/releases/tag/v0.6.0) 的干净源码构建，提交 `ca635739e68565a418a36d6d968ad737de1a5712`，重建说明见[自托管 runner](ci-e2e-runner.md)。
- [候选](https://github.com/lengyuqu/ifg/actions/runs/50864227873)与[正式构建](https://github.com/lengyuqu/ifg/actions/runs/50874522128)的五个归档均下载并匹配各自的 SHA256SUMS，每包 41 份手册与源码一致。macOS arm64 在本机验证，Linux arm64 和 amd64 在 Alpine 3.21 容器验证，macOS Intel 和 Windows x86_64 在 GitHub 原生 runner 解包验证。
- 候选与正式 macOS arm64 包分别连接对应的 IronForge 0.6.0 镜像，通过 14 项基础 E2E、1 项 fork 恢复、2 项工作流专项。另实测浏览器授权、私有仓库与 PR、看板、搜索、扩展安装升级和后台登录。正式 GHCR 镜像的认证 OpenAPI 快照与基线逐字节相同。
- [Homebrew](https://github.com/lengyuqu/homebrew-ifg/commit/808eced55721d3f7faaa9762bfa9997aeb6d56a8) 在隔离 macOS arm64 前缀安装并通过 `brew test`，二进制与正式包一致。[Scoop](https://github.com/lengyuqu/scoop-ifg/commit/ead4ec5a5196519e062b19f8f046ebcd36d32c89) 清单 URL 及 SHA-256 与正式 ZIP 一致。未实测 Windows Scoop 安装、GUI 和 SmartScreen。

## v0.10.0 发布验收（2026-12-01）

- `v0.10.0` 指向 `38086e77d068f552e152902e2b35d3feeca3fad2`。Linux 检查、Windows 检查和固定基线 E2E 均通过。自托管 E2E 首次在 Rust 工具链下载时遇到镜像站 HTTP 504，重跑失败任务后通过。[GitHub CI](https://github.com/lengyuqu/ifg/actions/runs/46619588404)
- 候选和正式发布的五个归档均已下载，逐个匹配各自的 `SHA256SUMS`，随包 man 页与源码一致。macOS arm64 在本机、Linux arm64 与 amd64 在 Alpine 容器、macOS x86_64 与 Windows x86_64 在 GitHub 原生 runner 验证了归档中的 `ifg 0.10.0`。[候选构建](https://github.com/lengyuqu/ifg/actions/runs/46619597041) · [正式发布工作流](https://github.com/lengyuqu/ifg/actions/runs/46623468699) · [GitHub Release](https://github.com/lengyuqu/ifg/releases/tag/v0.10.0)
- 干净检出通过固定基线 IronForge 0.2.0 的 11 项 E2E，以及 IronForge 0.5.3 的 fork 恢复专项。源码构建、候选包和正式包分别在隔离的 0.5.3 实例验证了受限 PAT 登录与撤销、fork 与分支和标签查询、SSH 公钥、Webhook、团队仓库权限和 Git 仓库导入。Git 导入通过隔离来源验收，外部 GitHub 来源的试跑在该实例的服务端克隆阶段失败。CNB 部分重试由模拟测试覆盖。[IronForge 0.5.3 发布](https://github.com/lengyuqu/ironforge/releases/tag/v0.5.3)
- Homebrew 已同步四个归档的 URL 和哈希，并在隔离的 macOS arm64 前缀完成安装与 `brew test`。Scoop 清单已同步并匹配正式发布的 Windows ZIP。[Homebrew](https://github.com/lengyuqu/homebrew-ifg/commit/a7565a194931c002bfcfc19eed9c2f9c2eebeb06) · [Scoop](https://github.com/lengyuqu/scoop-ifg/commit/b2f0e86022644b9598831fe3e743bc6da310be40)

## v0.9.2 发布验收（2026-12-01）

- `v0.9.2` 指向 `93056f3354b8edf6a330f2697956e1e0b6e2b41d`。Linux 检查、Windows 检查和固定基线 E2E 均通过。Linux 首轮的临时编辑器测试遇到 `Text file busy`，同一提交重跑失败任务后通过。 [GitHub CI](https://github.com/lengyuqu/ifg/actions/runs/46459356963)
- 候选和正式发布的五个归档均下载并逐个匹配各自的 `SHA256SUMS`。macOS arm64 在本机、Linux arm64 与 amd64 在 Alpine 容器、macOS x86_64 与 Windows x86_64 在 GitHub 原生 runner 验证了归档中的 `ifg 0.9.2`。五个归档均含对应版本的 man 页。 [候选构建](https://github.com/lengyuqu/ifg/actions/runs/46459372145) · [正式发布工作流](https://github.com/lengyuqu/ifg/actions/runs/46464810466) · [GitHub Release](https://github.com/lengyuqu/ifg/releases/tag/v0.9.2)
- 源码构建以及候选和正式发布的 macOS arm64 二进制，分别在隔离的 IronForge `v0.5.2` 容器通过 11 项常规 E2E 和 1 项 fork 恢复专项。服务端使用官方镜像 `sha256:e0fd86c905fe8dda071c7c8eaa76707f713512335c9606a6e9a34788f835312d`，OCI 源码标签为 `ca3ddd021a691b8b84ac21e2e304d93a12484a38`。 [IronForge 发布](https://github.com/lengyuqu/ironforge/releases/tag/v0.5.2)
- Homebrew 已同步四架构 URL 和哈希，并在隔离的 macOS arm64 前缀完成安装与 `brew test`。Scoop 已同步 Windows ZIP 的 URL 与哈希，清单与正式发布附件一致。 [Homebrew](https://github.com/lengyuqu/homebrew-ifg/commit/41c5c17858f1efca6e4145331513ece78cc446e8) · [Scoop](https://github.com/lengyuqu/scoop-ifg/commit/72ab8ea4aa81689f281ba27fb23f67d75692dbc3)

## 候选验收（2026-11-22）

候选取自 GitHub `main` 的 `b22df177bdf933208003bb087599d278ad93cce9`，工作区版本为 `0.9.0`。[该提交的 CI](https://github.com/lengyuqu/ifg/actions/runs/44882595879) 中 Linux `check`、Windows 检查和固定基线 Docker E2E 全部通过。

### 五平台候选产物

[手动打包运行](https://github.com/lengyuqu/ifg/actions/runs/44933381875) 的 `headSha` 与候选一致，`unix`、`windows` 和 `checksums` 成功，`publish` 已跳过。本轮未创建 Git tag 或正式 Release。

[候选制品](https://github.com/lengyuqu/ifg/actions/runs/44933381875/artifacts/14719411833) 已下载至 `dist/github-b22df17/packages/`。四个 tar.gz 和一个 Windows ZIP 均匹配合并后的 `SHA256SUMS`，归档内包含对应架构的二进制及 man 页。

| 目标平台 | 运行验证 |
|---|---|
| macOS arm64 | 本机解包后验证 `ifg --version` 和 Bash 补全。 |
| macOS x86_64 | GitHub Intel macOS runner 原生解包后验证 `ifg --version` 和 man 页。 |
| Linux arm64、x86_64 | 分别在对应架构的 Alpine 3.21 容器验证 `ifg --version`、Bash 补全及 man 页。 |
| Windows x86_64 | GitHub Windows runner 原生解包后验证 `ifg.exe --version` 和 man 页，本地复核 ZIP 完整性。浏览器、终端外观、GUI 编辑器及 SmartScreen 仍待实机交互验收。 |

### 新版 IronForge 兼容性

从 IronForge 提交 `6542845284ba2db347e6ad319706c832939c25b3` 的 `git archive` 构建 Linux arm64 镜像 `sha256:6846efa2b3ff42f0e89116340cffb40682c2ca04d1f3090d0a3373680e926da1`。隔离实例健康，服务端版本为 `0.2.0`，能力接口回报相同构建提交及 `build_dirty=false`。客户端在候选 SHA 的干净检出上构建，测试使用临时容器、临时数据和测试账号。

| 场景 | 结果 |
|---|---|
| 常规 E2E 与 fork 镜像专项 | `scripts/e2e-docker.sh` 的 11 项通过。`--fork-mirror` 的 1 项通过，删除测试 fork 的源分支和源仓库后，仍可从目标仓库镜像恢复同一 head SHA。 |
| `commit create` | dry-run 后分支未移动，实际写入产生新提交。旧 SHA 被拒为 `REF_ADVANCED`，分支仍停在新提交。 |
| `commit apply-patch`、`cherry-pick`、`revert` | Git 中可读到补丁后的文件内容，撤销后的 tree 与原始 tree 相同。 |
| `pr readiness`、`pr update-branch` | 无冲突 PR 可合并，dry-run 后 head 未移动，实际更新后可从 head 读到 base 的新增文件。 |
| `branch delete` | dry-run 保留测试分支，确认删除后远端引用消失。 |
| `context index`、`symbols`、`map` | 对指定提交建立索引后，找到预期函数和源文件。 |
| Agent 账号与令牌 | 创建、查看、列表通过。限定仓库和分支的令牌可创建、列出和撤销。密钥文件权限为 `0600`，创建响应不含密钥。 |
| 草稿命名空间 | 创建和列表通过，续期后到期时间延长，关闭后进入 `expiring`。 |
| 通知偏好 | 全局静音与单仓库显式开启同时保存，重新读取后均生效。 |

从 GitHub 下载的 macOS arm64 候选包解包后，用其中的 `ifg` 在同一镜像的临时实例上重复执行新增命令验收，8 组全部通过。本地证据位于 `dist/github-b22df17/`，包含镜像构建、两次 E2E、新增命令及候选包验证日志。

## Unreleased 验收（2026-11-10）

本轮只准备候选版本，工作区版本仍为 `0.9.0`；不创建发布 tag，不发布 GitHub Release，不更新 Homebrew tap。手动运行 `release.yml` 只构建和校验产物，`publish` job 仅在 `v*` tag 的 push 事件执行。

### 变更摘要

- 修复文件回退 PAT 被旧 keyring 条目覆盖，以及 URL 协议/部署路径变化时自动复用配置凭据的问题。
- 默认仓库列表按实际 PAT 识别账号；统一分支 ref 匹配与 fork PR 目标库镜像回退。
- 修改接口拒绝非空的无效 JSON 响应；stdout 写入失败返回非零，BrokenPipe 保持正常结束。
- 统一 JSON/模板支持规则、保留搜索扩展字段，并修复 doctor 的按主机凭据助手提示。
- 增加原生 keyring 恢复验证和显式选择的 fork 镜像真实服务兼容性场景。
- Windows 原生验收发现并修复协作模块条件编译与编辑器临时文件共享冲突；测试改用跨平台临时目录，并兼容 jq 的 CRLF 输出。
- 自托管 CI 使用独立 `CARGO_HOME` 和缓存前缀，防止缓存清理删除 runner 用户已有工具或注册表凭据。

### 证据与边界

| 项目 | 状态 | 证据或后续动作 |
|---|---|---|
| 候选源码 | 已提交并同步 | `1f31c8b08efe765d0fe8af00667bb547987e0933`；包含核心修复 `2ee746c`、验收补充 `70c8573`、Windows 修复 `dba2032` / `e69837a` 和 CI / 测试修正；候选已同步至 CNB、git233、GitHub 的 `main`，后续归档提交仅含文档 |
| 本地核心门禁 | 通过 | 候选 `1f31c8b`，macOS 251 项测试；fmt、Clippy、man、依赖边界与 cargo-audit（263 个依赖、1430 条公告）通过 |
| 固定基线 E2E | 通过 | `1f31c8b` 的干净检出，11 项通过；镜像 `sha256:257a6167ab94a4735abfe53060d758bbe080b36f0f419aed0950d8ac208fa627`，服务端提交 `7d27c2d519674194ab016bcfb8f13f235fe4ed81` |
| macOS 原生 keyring | 通过 | 候选 `1f31c8b`：`IFG_KEYRING_TEST=1 cargo test -p ifg --bin ifg native_ --locked -- --test-threads=1`，2 项通过；只操作独立测试条目并检查清理。恢复测试构造写失败后的文件状态，并使用真实钥匙串读写，不锁定用户钥匙串 |
| CNB CI | 已恢复并通过 | [`e69837a` 完整门禁](https://cnb.cool/zdzso/ifg/-/build/logs/cnb-kk6-1k70qn12p)：1 核节点，Linux 249 项测试及工具链、审计、检查全部成功；此前 [`70c8573`](https://cnb.cool/zdzso/ifg/-/build/logs/cnb-r0i-1k70oi6eu) 亦通过 |
| 后续 CNB 同步 | 明确跳过重跑 | 验收时查询本月剩余 256 核秒，不足一次任务预留。`e69837a..1f31c8b` 只修改 CI、两个测试及 runner 文档，运行时代码和依赖完全相同；按 [CNB 跳过机制](https://docs.cnb.cool/en/build/skip-pipeline.html) 以 `git push -o ci.skip` 同步，最终文档提交使用 `[ci skip]`。跳过不算 CI 通过，候选精确 SHA 由 GitHub 验证 |
| GitHub Linux / Windows CI | 通过 | [候选 `1f31c8b` 的完整运行](https://github.com/lengyuqu/ifg/actions/runs/42680895047)：Linux 249 项、Windows 244 项、隔离固定基线 E2E 11 项全部通过；Windows 原生凭据读写、删除及文件回退恢复测试实际执行成功 |
| fork 删除场景 | 通过 | 干净 `1f31c8b`，`--fork-mirror` 专项 1 项通过：删除源分支、再删除 fork 仓库后，仍从目标镜像恢复 head `bbb676e4b84f7967075eff7e101b33d1cdced86a` |
| 兼容服务端来源 | 已核对 | 从提交 `1c1559f32bd777cfb5c5c6279027f2ea60dfd75c` 的 `git archive` 构建；镜像 `sha256:a1900f680da2ebe9cc3f831e614761476a5e0d774adf62ef5e69f5ca651c0f8d`；能力接口报告相同提交、`build_dirty=false`；未修改 IronForge 工作区或部署 |
| 本地 Unix 候选包 | 历史补充通过 | `70c8573` 的 4 个 tar.gz 和 man 页齐全；macOS arm64、Linux arm64/amd64 容器基本运行通过，Linux `/dev/full` 写入错误返回非零；本机无 Rosetta，macOS x86_64 运行留给 Intel GitHub runner。最终候选以如下 GitHub 产物为准 |
| 五平台 GitHub 候选产物 | 通过 | [手动候选构建](https://github.com/lengyuqu/ifg/actions/runs/42681756618)，源码 `1f31c8b`；Unix、Windows、checksums 均成功，`publish` 明确跳过。4 个 tar.gz、1 个 zip、统一 SHA256SUMS 已下载复核，与实际执行的安装包字节一致 |
| 候选安装与运行 | 通过 | macOS x86_64 在 Intel runner、Windows x86_64 在 Windows runner 解压后运行 `--version` 并检查 man 页；macOS arm64 在本机、Linux arm64/amd64 在干净 Alpine 3.21 容器执行 `--version` 与 Bash completions；两个 Linux 包的 `/dev/full` 写入均返回错误及退出码 1。容器执行不代表物理 Linux 桌面验收 |

> 注：CNB 仓库已从 `zdzso/ifg` 迁移至 [`lengyuqu/ifg`](https://cnb.cool/lengyuqu/ifg)。上表 CNB 构建日志链接指向历史仓库，作为既往验收证据保留。

五个包的文件名、SHA-256 与执行方式见 [产物验收明细](release-evidence-2026-11-10.json)。GitHub 合并制品名为 `candidate-1f31c8b08efe765d0fe8af00667bb547987e0933`；本机副本位于被 Git 忽略的 `dist/github-1f31c8b/`，包含官方 `SHA256SUMS` 和 `VALIDATION.json`。GitHub 构建缓存保存成功后，工作流完整结束为成功。

候选构建不能代表正式发布。负责人选择本轮仅完成自动验证：Windows GUI、SmartScreen、浏览器与编辑器交互明确列为后续实机待办，不标记为通过。

已有平台限制继续适用：Windows 安全协作会话文件存储尚不支持，见 [Windows 验证清单 V9](windows-verification.md)；本轮没有将其记作已实现或已验收功能。
