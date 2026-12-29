# E2E 自托管 runner（可选）

GitHub 的 `e2e` job 使用 `bash scripts/e2e-docker.sh` 启动**隔离的临时实例**，不读取部署实例的 URL 或 PAT。脚本使用 `Cargo.toml` 中固定的本地镜像 ID，结束时清理临时容器和数据；日志记录镜像、候选提交、工作区状态和服务健康信息。

## 1. Runner 前置条件

日常 CI 只使用 Linux。E2E 默认跳过，启用前需要 Linux 自托管 runner、Git、Rust、Docker、`curl` 和 `openssl`。本地仍可在 macOS 或 Linux 手动运行。启动 runner 的用户必须能够访问 Docker 引擎，并预先拥有固定镜像：

```bash
baseline=$(sed -n 's/^ironforge_image_id = "\([^"]*\)"/\1/p' Cargo.toml)
docker image inspect "$baseline" --format '{{.Id}}'
bash scripts/e2e-docker.sh
```

若镜像不存在，先从可核对来源恢复该精确镜像；不要悄悄改为 `latest`。镜像 ID 和能力接口报告的构建提交记录在 `Cargo.toml`；能力接口自报信息不是供应链签名。更新基线时须同步镜像来源、`Cargo.toml`、OpenAPI 快照并重新验证。

IronForge 0.11.0 发布后的多 Agent 协作 P0 第二阶段开发基线使用 [IronForge 提交 `74c4c6bfe1d9`](https://github.com/lengyuqu/ironforge/commit/74c4c6bfe1d9615e355b846c63058a030c19ed15) 的源码归档和仓库 Dockerfile，在 Linux arm64 环境构建。镜像 ID 为 `sha256:be5c6bec560ca8365428075c435f703ab7f0a7d4b791693800b3b627f8a4bee7`，服务端版本为 `0.11.0`。完整提交号与干净构建标记由隔离实例的能力接口核实。经认证的 OpenAPI 快照位于 `fixtures/openapi/openapi-v0.11.0.json`。

在 IronForge 仓库重建时可使用以下命令。重新构建后请核对镜像 ID，并用新建的临时账户重新获取和比较快照。

```bash
sha=74c4c6bfe1d9615e355b846c63058a030c19ed15
git archive "$sha" | docker build \
  --build-arg IRONFORGE_BUILD_COMMIT="$sha" \
  --build-arg IRONFORGE_BUILD_DIRTY=false \
  -t ironforge:ifg-p02-74c4c6bfe1d9 -
```

## 2. 注册与开关

通过 GitHub 仓库 Settings → Actions → Runners 注册机器，添加 `ifg-e2e` 标签。先确认同一台在线机器具有 `self-hosted`、`linux` 和 `ifg-e2e` 三个标签并通过基线测试，再启用开关，避免任务排队。原有的 `IFG_E2E_ENABLED` 开关不再生效。

```bash
gh api /repos/OWNER/REPO/actions/runners
gh variable set IFG_LINUX_E2E_ENABLED --body true
```

当前工作流不需要 `IFG_E2E_URL` / `IFG_E2E_PAT` Secrets；已有 Secrets 不会被删除，但此 job 不再引用它们。默认套件现有 14 项，覆盖仓库生命周期、模板、Fork 同步、Issue 转移、CI 写入边界，以及 REST、搜索与看板对同一 Issue 的一致性。以下专项独立运行。

## 3. Fork 恢复与工作流专项

在 ifg 仓库执行以下命令。每次调用都会创建并清理一个独立容器。

```bash
bash scripts/e2e-docker.sh --fork-mirror
bash scripts/e2e-docker.sh --workflows
bash scripts/e2e-docker.sh --ci-triage
bash scripts/e2e-docker.sh --ci-events
bash scripts/e2e-docker.sh --issue-collab
bash scripts/e2e-docker.sh --issue-search
bash scripts/e2e-docker.sh --dashboard-output
bash scripts/e2e-docker.sh --repo-files
bash scripts/e2e-docker.sh --repo-policy
bash scripts/e2e-docker.sh --release-assets
bash scripts/e2e-docker.sh --extension-skill
bash scripts/e2e-docker.sh --pr-workflow
bash scripts/e2e-docker.sh --repo-ops
bash scripts/e2e-docker.sh --projects
bash scripts/e2e-docker.sh --release-trust
bash scripts/e2e-docker.sh --auth-refresh
bash scripts/e2e-docker.sh --collab-registry
bash scripts/e2e-docker.sh --collab-context
bash scripts/e2e-docker.sh --project-links
bash scripts/e2e-docker.sh --issue-pr-actions
bash scripts/e2e-docker.sh --search-output
bash scripts/e2e-docker.sh --automation-git
bash scripts/e2e-docker.sh --org-projects
bash scripts/e2e-docker.sh --ci-scopes
bash scripts/e2e-docker.sh --org-grants
bash scripts/e2e-docker.sh --build-provenance
bash scripts/e2e-docker.sh --recovery
bash scripts/e2e-docker.sh --pr-review-flow
bash scripts/e2e-docker.sh --query-filters
bash scripts/e2e-docker.sh --cli-automation
bash scripts/e2e-docker.sh --project-lifecycle
bash scripts/e2e-docker.sh --repo-merge-policy
bash scripts/e2e-docker.sh --release-targets
bash scripts/e2e-docker.sh --issue-lifecycle
bash scripts/e2e-docker.sh --project-presentation
bash scripts/e2e-docker.sh --list-query
bash scripts/e2e-docker.sh --pr-desk
bash scripts/e2e-docker.sh --repo-tools
bash scripts/e2e-docker.sh --owner-search
bash scripts/e2e-docker.sh --issue-artifacts
bash scripts/e2e-docker.sh --issue-develop
bash scripts/e2e-docker.sh --cache-key
bash scripts/e2e-docker.sh --script-compat
bash scripts/e2e-docker.sh --issue-pr-inputs
bash scripts/e2e-docker.sh --run-compat
bash scripts/e2e-docker.sh --artifact-lifecycle
bash scripts/e2e-docker.sh --exact-search
bash scripts/e2e-docker.sh --team-review
bash scripts/e2e-docker.sh --numeric-projects
bash scripts/e2e-docker.sh --repo-governance
```

- `--fork-mirror` 在删除源分支和源仓库后，从目标仓库的 PR 镜像恢复同一提交。
- `--workflows` 验证工作流定义、手动触发、停用及恢复。
- `--ci-triage` 验证 CI 筛选、失败摘要、日志、重跑、手动执行和制品下载。
- `--ci-events` 验证工作流源文件、环境审批、Secret 批量导入、单作业/整条重跑尝试快照、同分支多 SHA 隔离、取消/删除保护与 `events wait`（PR 合并、运行终态、发布）。
- `--issue-collab` 验证 Issue 分派、增量修改、附件、标签克隆以及父子和阻塞关系的双向查询、版本保护与防环。
- `--issue-search` 验证 `@me` 身份解析与受限令牌报错、Issue 关系快捷参数原子创建与编辑、模板发现选择、创建/评论附件报告、评论 `--create-if-none`、搜索新条件（里程碑/提及/参与者/归档/跨仓范围）、撤权后的可见性与计数，以及 `--items`/嵌套字段/字段发现/严格校验。
- `--dashboard-output` 注册隔离账号并跨仓创建超过 100 条指派 Issue，验证分页汇总、字段投影、JSONL 和 jq。
- `--repo-files` 验证私有仓库的目录/文件读取（中文、空格、特殊字符、二进制、空文件、同名分支/标签与精确 SHA）、模板内容、筛选列表与本地仓库发布（保留工作树/原有 remote/凭据，单分支推送与失败恢复）。
- `--repo-policy` 在隔离仓库和临时 SSH 公钥下验证仓库部署密钥、分支/标签保护规则 CRUD、只读预检与真实 Git 推送/PR 结果对比；脚本同时发布容器 SSH 端口并通过 `IFG_E2E_SSH_PORT` 驱动真实部署密钥传输。
- `--release-assets` 在隔离实例创建稳定版与更新的预发布、私有仓库草稿、含斜杠的标签和附件，验证最新正式版选择、精确标签、过滤排序、源码归档对应目标提交、下载校验/幂等重试，以及 verify/verify-asset 的完整性报告与篡改检测。另测同名重试、条件替换、改名后按 ID 下载校验和远端核验不增加下载计数。
- `--extension-skill` 在隔离实例上验证扩展发现（搜索/浏览/Release 兼容性判断）与完整 Skill 生命周期（从 Git ref 发布、搜索、预览、按摘要安装、升级/回滚、移除、组织与受限 PAT 权限）。
- `--pr-workflow` 验证 PR 编辑（里程碑三态、`--body-file`、base、标签/指派增量）、评论归属与普通评论/审查线程区分、列表筛选分页、fork 与同名分支、绑定预期 SHA 的自动合并/合并队列、合并冲突、普通合并与 squash/rebase 的回退差异及权限撤销。
- `--repo-ops` 在隔离实例和临时账号/组织中验证分支与标签（`git ls-remote` 比对、预期 SHA、同名分支/标签歧义、权限撤销与归档）、提交 diff/签名、星标/关注、主题分页前筛选、组织 fork、仓库改名/转移后 P0 Release 制品可读及旧路径复用不串仓、同实例测试凭据下的拉取/推送镜像（含失败同步不损坏原数据）以及 autolink 预览/确认/CRUD。该场景仅在一次性容器内启用 `IRONFORGE_ALLOW_LOCAL_OUTBOUND=1`，让镜像访问容器自身的 HTTP Git 端点；不接触任何外部托管平台。

- `--projects` 验证个人跨仓项目、状态和版本冲突、可见性、仓库生命周期与旧看板兼容性。
- `--release-trust` 验证显式默认版本、并发更新、清单签名、信任与仓库改名转移。
- `--auth-refresh` 自动启动两个独立实例，验证凭据诊断、重新授权、组织权限和跨实例隔离。
- `--collab-registry` 验证模板版本、任务组关联、健康度与搜索、MCP 注册表和分发预览。新终端从锚仓发现组，再读取关联任务。授权、撤权前后分别核对可见链接和任务上下文。
- `--collab-context` 验证任务上下文、路径重叠提示、分页、会话结束与改派，以及读取前后的任务与已读水位。两个协作专项均核对构建提交和干净标记。

- `--project-links`、`--issue-pr-actions` 使用 Python 3 选择回环端口和独立匿名卷，重启测试实例后复核归档及关闭数据。
- `--search-output` 验证跨仓筛选、输出、分页及撤权。
- `--automation-git` 验证 Git 浅克隆、持久事件订阅、清理水位和缓存范围。仅以隔离辅助容器中的 Python 写入测试夹具。辅助容器没有网络、宿主目录或 Docker 套接字，只与本次服务端共享匿名数据卷。清理时删除测试卷。

这四组如需改用临时镜像，须同时设置 `IFG_E2E_IMAGE` 和对应的完整 `IFG_E2E_BUILD_COMMIT`。各组按单线程执行。

下列专项由 `scripts/e2e-p2.py` 启动，依赖 Python 3 和支持 Ed25519 的 OpenSSL。使用自定义镜像时同时设置 `IFG_E2E_IMAGE` 与 `IFG_E2E_BUILD_COMMIT`。每组在临时实例上检查实际提交和干净构建标记。所有端口只绑定回环地址。

- `--project-presentation` 验证仓库看板消歧、组织项目 README、条目字段、组合条件和成员退出后的搜索可见性。
- `--list-query` 对照普通列表、限定仓库的高级查询和混合检索，验证分页及撤权。
- `--pr-desk` 验证冲突状态、评论编辑器、草稿切换、回退 PR 和评审撤销。撤销当前唯一的批准后，合并就绪检查必须报告零票。
- `--owner-search` 验证用户与组织跨仓检索、空仓和扫描截断。
- `--issue-artifacts` 验证 Issue 文档与链接、历史版本及访问范围。
- `--issue-develop` 验证双仓读写、目标分支检出、撤权、重试以及分支改名和删除后的 Issue 关联。
- `--script-compat` 验证严格迁移检查和兼容的输出、请求方法。
- `--issue-pr-inputs` 验证 Issue URL 与关系参数及列表入口。
- `--run-compat` 分别使用内置和外部 Runner 验证 run 命令。
- `--artifact-lifecycle` 验证文档下载、版本、删除及恢复。
- `--exact-search` 验证提交和目录树的精确检索、跨仓可见性与索引语言、保存和重放。
- `--team-review` 验证团队与个人评审并存、组织审批门槛、批准去重与撤销。
- `--numeric-projects` 验证数值精度、布尔查询、分页计数、源仓关闭 Issue 后的搜索和项目可见性、复制和草稿转换。
- `--repo-governance` 验证组织规则继承、Git 写入、合并检查、Issue 和 Wiki 开关以及 Fork 授权。
- `--cache-key` 分别使用内置与外部 Runner，验证变量展开后的精确缓存键与摘要匹配。
- `--repo-tools` 验证仓库主页、指定分支 README、浏览器链接和真实 Git Fork、clone 与 remote 恢复。
- `--project-lifecycle` 验证项目关联、模板、草稿复制、删除和恢复。
- `--repo-merge-policy` 用真实 Git 仓库验证即时合并、自动合并、队列和源分支清理。
- `--release-targets` 验证草稿目标、轻量与附注标签的条件清理及 Git 读回。
- `--issue-lifecycle` 验证类型筛选、软删除、重启恢复和项目可见性。仅重启带匹配标签、名称和回环端口的专用容器。
- `--org-projects` 验证成员角色、条目可见性、转移、项目规划、草稿转换、复制和重启恢复。
- `--org-grants` 验证同意、收窄、撤销与实际读写。当前派生会话只支持明确登记的仓库与 Issue 操作、授权仓库列表，不能管理组织项目、CI 配置或发布证明。
- `--ci-scopes` 用内置和外部 Runner 分别验证变量及 Secret 继承、审批、重跑、遮蔽和恢复。外部 Runner 还验证排队期间审批权限撤销。
- `--build-provenance` 用两种 Runner 从真实作业上传制品，验证组织变量、仓库覆盖、失败后重试、取消、跨仓拒绝、Release 绑定和本地严格校验。内置模式还验证签发密钥轮换与重启。密钥仅为本次测试生成，独立于发布者信任。

`--cli-automation`、`--run-compat`、`--cache-key`、`--ci-scopes`、`--build-provenance`、`--workflows`、`--ci-triage`、`--ci-events` 与 `--automation-git` 为容器内测试仓库的 shell 步骤开启 `--allow-host-execution`。临时容器不挂载宿主目录或 Docker 套接字。请勿将此开关用于现有服务。

以下专项也由 `scripts/e2e-p2.py` 管理独立临时实例，每次核对完整构建提交与干净标记。

- `--recovery` 在提交后模拟丢失响应并重启，核对写入回执、项目检索、附件、讨论锁与原子重开。
- `--pr-review-flow` 使用真实 Git 仓库，验证提交填充、差异排除、评审人和附件组合、自定义合并消息及 fork 更新。
- `--query-filters` 验证跨仓筛选、保存条件与默认分支文件大小。测试启动专用带标签的容器，重启后复查采样。
- `--cli-automation` 分别用内置和外部 Runner 验证诊断重跑、尝试历史、变量导入、缓存、制品、别名与标签。在旧端验证拒写时，另指定旧的 `IFG_E2E_IMAGE`、它自报的 `IFG_E2E_BUILD_COMMIT` 并设置 `IFG_E2E_DEBUG_RUNNER=legacy`。

## 4. 安全边界

`e2e` job 只接受所有者仓库 `main` 的 push，并要求 `IFG_LINUX_E2E_ENABLED=true`；fork PR 不运行自托管任务。保留工作流中的事件、分支与仓库所有者检查。

自托管 E2E 优先用 `$HOME/.cargo/bin/rustup which --toolchain stable rustc` 定位已安装的 stable 工具链。确认同一目录下的 rustc 和 cargo 均可执行后，仅将该目录加入当前任务的 PATH，避免 mise 在临时 CARGO_HOME 中重复下载 rustup。找不到可用工具链时仍通过 `dtolnay/rust-toolchain@stable` 安装。Runner 维护者可定期更新本机 stable，GitHub 托管的 Linux 检查仍安装当前 stable。

仅设置 `CARGO_HOME` 不能隔离 Cargo 从工作目录祖先读取的 `.cargo/config.toml`。自托管任务在文件系统根目录使用显式 `--manifest-path`，先按 `Cargo.lock` 为本机目标获取依赖，再以 `IFG_E2E_ISOLATE_CARGO=1` 和 `CARGO_NET_OFFLINE=true` 构建并运行测试。这样即使检出目录位于用户主目录下，构建和测试也不会继承用户配置的镜像源。本地直接运行脚本仍沿用原有 Cargo 配置。

CI 不执行 `docker compose up`，不替换已有部署，不复用个人 PAT。所有新建账号、仓库和测试 Release 都位于隔离容器的临时数据目录内。

自托管 job 的 `CARGO_HOME` 指向 runner 临时目录，使用独立缓存前缀。缓存清理不得作用于用户的 `~/.cargo`，否则会清除已有 Cargo 工具和注册表凭据。

仍可手动连接专用测试实例：`IFG_E2E_URL` / `IFG_E2E_PAT` 配合 `scripts/e2e.sh`。这是与自动 CI 不同的操作，须自行确认实例和测试账号；禁止指向生产数据。

## 5. 关闭

```bash
gh variable set IFG_LINUX_E2E_ENABLED --body false
```

GitHub Actions 执行日常开发检查和发布验证。候选提交的 CI、固定基线 E2E 和新版服务端兼容性结果记录在 [发布验收清单](release-checklist.md)。
