**简体中文** | [English](README.md)

# ifg

[IronForge](https://github.com/lengyuqu/ironforge) 的命令行客户端：在终端里通过 REST API 操作仓库、Issue、PR、CI 和 Release，定位类似 GitHub 的 `gh`、Gitea 的 `tea`。

> v0.17.0 支持多 Agent 批次协作、资源预算和交接审核。配合 IronForge 0.12.0 可发现协作组、请求团队评审和配置仓库治理。

## IronForge 是什么？`ifg` 在其中的位置

`ifg` 单独存在没有意义：它只是一个客户端，它要连的服务端是 **IronForge**——一个用 Rust 从零实现、以单个服务端二进制（外加静态 Web 资源）部署的自托管 Git 托管平台。如果你没接触过 IronForge，这一节就是下文所有内容缺的那块背景。

**IronForge 是一个 Git 托管平台**，与 GitHub、GitLab、Gitea、Forgejo 同类：提供仓库（HTTP 与 SSH）、Issue、Pull Request 与代码评审、Wiki、Release 与包产物、CI/CD 流水线、组织与团队、通知、审计日志、代码搜索和 Web UI。它真正想解决的不是「再做一个 Gitea」，而是**为 AI Agent 编程而设计**：

- **Agent 是一等主体。** Agent 是独立账号（`kind = agent`），归属某个人类所有者，权限不超过所有者；没有人类登录入口，不能批准 PR，也不能建仓库或组织。
- **最小权限令牌。** PAT scope 阶梯 `repo:read` < `repo:collab` < `repo:write` < `repo`；令牌可收窄到指定仓库（`repos`）和分支模式（`refs`，如 `agent/*`）。
- **可预览、可并发、可重试的写入。** 文件提交、PR 创建与合并支持 `dry_run`、`expected_sha`（分支已前进则返回 `409 REF_ADVANCED`）和 `Idempotency-Key`；批量提交让 N 个文件改动成为 **1 个 commit = 1 次 CI**。
- **「改 → 推 → 看 CI → 修」的短闭环。** CI 长轮询等待、增量/尾部日志且失败 job 自带 `failure_summary`、仓库事件日志 + 长轮询（不需要公网 webhook 地址）、按 token 预算裁剪的 PR 聚合上下文。
- **读代码省 token。** AI 友好端点（仓库摘要、分页文件树、代码搜索）、符号定义索引、带窗口的文件读取。
- **多 Agent 协作。** 围绕任务的会话协作：消息、阻塞声明、交接、结构化提问与答复、不可变的决定记录、任务依赖、完成条件、断线恢复用的上下文包；人类通过 Web UI 介入。
- **MCP 原生接入。** `ironforge-mcp` 把 API 暴露成 MCP 工具（stdio 与 streamable HTTP），编码 Agent 无需调用 shell 就能操作 IronForge。

因此各部分的职责是：

| 组件 | 角色 |
|---|---|
| **IronForge 服务端**（`ironforge serve`） | 平台本体：Git 存储、数据库、Web UI、REST API、CI runner。需要自托管部署与运维。 |
| **`ironforge` 二进制** | 服务端/运维工具：`serve`、`migrate`、`backup`/`restore`、`create-user`、`create-repo`、`runner` 等，直接连数据库与磁盘。 |
| **`ironforge-mcp` 二进制** | Model Context Protocol 服务：把 IronForge 的 API 以 MCP 工具形式提供给编码 Agent。 |
| **`ifg`（本仓库）** | **面向人与脚本的命令行客户端**：同一套公开 REST API 之上的轻量纯 HTTP 客户端，相当于 GitHub 的 `gh`、Gitea 的 `tea`。 |

**`ifg` 刻意不是什么。** 与 `ironforge` 二进制不同，`ifg` 不连数据库、不做运维（`serve`、`migrate`、`backup`、runner 都与它无关），也不需要装在服务端：它是一个便携可执行文件，只用个人访问令牌（PAT）调用公开 REST API，可以装在任何能访问服务端的笔记本、容器或 CI runner 上。它也不替代 Web UI 或 `ironforge-mcp`——它从终端覆盖同一套 API，适合脚本、CI 任务和快速排查。

**使用它需要一个 IronForge 服务端。** 可以指向已有部署（`ifg auth login --host https://your-forge.example.com`），也可以自己起一个——单二进制与 Docker 部署方式见 [IronForge 仓库](https://github.com/lengyuqu/ironforge)。接好后用 `ifg doctor` 做端到端自检。

## 安装

发布产物：macOS（arm64/x86_64）与 Linux（musl 静态链接，arm64/x86_64）四架构 tar.gz、Windows（x86_64）zip，另附 `SHA256SUMS`，见
[Releases](https://github.com/lengyuqu/ifg/releases)。

Homebrew：

```bash
brew tap lengyuqu/ifg https://github.com/lengyuqu/homebrew-ifg.git
brew install lengyuqu/ifg/ifg
```

Scoop（Windows）：

```powershell
scoop bucket add ifg https://github.com/lengyuqu/scoop-ifg.git
scoop install ifg
```

两个包管理仓库：`lengyuqu/homebrew-ifg`（tap）与 `lengyuqu/scoop-ifg`（bucket）。manifest 源与发版同步脚本在本仓库的 `scoop-ifg/bucket/ifg.json`、`scripts/bump-scoop.sh` 和 `scripts/bump-tap.sh`。

SSH 克隆：`ifg repo clone OWNER/NAME --ssh`（`ssh://git@HOST:2222/...`，端口可用 `IRONFORGE_SSH_PORT` 覆盖）。

手动安装：

```bash
# 下载对应架构的 tar.gz 与同一 Release 的 SHA256SUMS
archive='ifg-0.17.0-<target>.tar.gz'  # 替换为实际文件名
if awk -v f="$archive" '$2 == f { print; n++ } END { if (n != 1) exit 1 }' SHA256SUMS > "$archive.sha256" &&
   shasum -a 256 -c "$archive.sha256"; then
  tar xzf "$archive" && sudo mv ifg /usr/local/bin/
else
  echo '校验失败或找不到唯一的校验记录，停止安装' >&2
fi
```

Windows（PowerShell）：

```powershell
$archive = 'ifg-0.17.0-x86_64-pc-windows-msvc.zip'
$entries = @(Get-Content .\SHA256SUMS | Where-Object { $_ -match ('^[0-9a-fA-F]{64}\s+\*?' + [regex]::Escape($archive) + '$') })
if ($entries.Count -ne 1) { throw '找不到唯一的校验记录，停止安装' }
$expected = ($entries[0] -split '\s+')[0]
if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $expected) { throw 'SHA-256 不匹配，停止安装' }
Expand-Archive -LiteralPath $archive -DestinationPath C:\tools\ifg
# 把 C:\tools\ifg 加入 PATH；升级前先退出正在运行的 ifg.exe
```

从源码（musl 交叉编译需 `zig` + `cargo-zigbuild`）：

```bash
scripts/release.sh   # 构建四架构产物到 dist/
cargo install --git https://github.com/lengyuqu/ifg.git ifg
```

## v0.17.0 新增功能

服务端功能请配合 [IronForge 0.12.0](docs/ci-e2e-runner.md) 使用。请将批次记录保存在构建目录之外，方便恢复本地工作。

- [批次派工](docs/collab-dispatch.md)后按影响范围[选测留证](docs/collab-checks.md)，集成前做[冲突预检](docs/collab-preflight.md)。
- 换终端后[查找批次或协作组](docs/collab-discovery.md)，对照[快照差异](docs/collab-snapshot.md)和[资源预算](docs/collab-budget.md)继续工作。
- 导出[交接包](docs/collab-bundle.md)供[独立审核](docs/collab-audit.md)。预算建议不会自动清理文件或调整并发。
- 支持请求团队评审、管理组织分支规则以及按 PR 显式授权维护者更新 Fork 分支。

- 用 [`--strict-gh`](docs/p1-cli-automation.md) 在执行前发现常见的脚本迁移错误。jq 表达式用 `--jq`，选择字段用 `--fields`。API 携带字段时显式指定 `-X GET` 或 `-X POST`。
- [Issue 与 PR 快捷操作](docs/p1-issue-pr-actions.md)支持同源 Issue URL、列表数量 `-L`、合并前核对 `--match-head-commit`，以及用 `--web` 打开 Issue 列表、PR 列表和差异页。
- `run list`、`run view`、`run watch` 操作现有运行记录。创建新流水线仍用 `ci run` 或 `workflow run`。
- `issue artifact download` 导出文档，`issue artifact history` 查看版本历史。删除会将文档移入回收站，回滚旧版本会产生新版本。

## v0.16.0 新增功能

新增查询和写入功能请配合 [IronForge 0.11.0](docs/ci-e2e-runner.md) 使用。

- 仓库看板用 `board`，个人或组织项目用 `projects`。旧别名 `project` 仍操作仓库看板。[项目角色与可见性](docs/p2-org-projects.md)决定项目访问范围，条目还要核对源仓权限。
- 使用 `issue list --query 'is:open author:@me'` 或 `pr list --query 'is:open review:approved'` 进行[高级列表查询](docs/p1-query-filters.md)。原有 `-S` 保留字面匹配。
- `pr status --conflict-status` 区分冲突和待完成的检查。被撤销的批准不再计入合并门槛，详见[机器输出和旧端兼容说明](docs/json-compatibility.md)。
- `repo view --branch` 查看指定分支。`repo fork --fork-name NAME --default-branch-only` 仅复制默认分支并设置 Fork 名称。
- 用 `search code "retry" --owner acme` 或 `search commits "fix" --owner acme` [按用户或组织检索](docs/p2-owner-search.md)，最多覆盖 128 个可读仓库，可翻阅全局排序后的前 100 条。
- 用 `issue artifact` 管理有版本记录的文档和链接。用 `issue develop 42 --branch-repo acme/client` 在另一个仓库创建开发分支，需要两个仓库的写权限。 配合对应的 IronForge 构建，`ifg branch rename` 改名后会更新 Issue 关联，删除分支会移除关联。开发分支名最多 255 个字符，每个路径段最多 255 个 UTF-8 字节。
- 用 `cache list --key build-linux` 精确匹配展开后的完整缓存键，或用 `--key-hash` 匹配 SHA-256 摘要。

## v0.15.0 新增功能

可恢复[项目及草稿](docs/p2-project-lifecycle.md)和[带类型的 Issue](docs/p2-issue-lifecycle.md)。用 `repo edit` 设置默认合并方式。合并后自动清理源分支默认关闭。[草稿发布目标修改和标签清理](docs/p2-release-targets.md)会核对 Git 对象身份。删除发布时默认保留标签，显式指定 `--cleanup-tag` 才会尝试清理。

配合[对应的服务端构建](docs/ci-e2e-runner.md)，可使用[写入与附件恢复](docs/p1-recovery.md)、[PR 评审与源分支变基](docs/p1-pr-review-flow.md)、[高级搜索和保存筛选条件](docs/p1-query-filters.md)、[脚本与诊断重跑](docs/p1-cli-automation.md)。写入结果不确定时先核对恢复记录。仓库大小筛选按默认分支的文件字节数采样。

## v0.14.0 新增功能

配合[对应的 IronForge 构建](docs/ci-e2e-runner.md)，可使用[项目关联与归档](docs/p1-project-links.md)、[Issue 关闭与 PR 讨论管理](docs/p1-issue-pr-actions.md)、[跨仓搜索与输出](docs/p1-search-output.md)及[事件订阅、CI 缓存与 Git 选项](docs/p1-automation-git.md)。

团队可使用[组织共享项目](docs/p2-org-projects.md)、[组织与环境级 CI 配置](docs/p2-ci-scopes.md)和[组织授权](docs/p2-org-grants.md)。[构建来源验证](docs/p2-build-provenance.md)单独核对成功工作流上传的制品与发布资产之间的关联，发布者签名仍独立验证。

## v0.13.0 新增功能

v0.13.0 支持[个人跨仓项目](docs/p2-projects.md)、[默认发布版本和签名证明](docs/p2-release-trust.md)、[凭据诊断与重新授权](docs/p2-auth-refresh.md)、[协作模板与 MCP 注册表](docs/p2-collab-registry.md)。使用 `ifg projects` 跟踪跨仓工作，原有 `ifg project` 仍是 `ifg board` 的别名。配套服务端提交见 [E2E 基线](docs/ci-e2e-runner.md)。

## 快速上手

```bash
ifg auth login --host https://your-forge.example.com --web  # 浏览器授权
# 也可使用 ifg auth login --host https://your-forge.example.com 并按提示粘贴 PAT
ifg version                                            # 客户端 + 服务端版本
ifg repo create demo --init
ifg repo create demo --init --readme default --license mit --gitignore rust,python   # README/LICENSE/.gitignore 模板
ifg repo create notes --template yourname/starter        # 从标记为模板的仓库复制
ifg repo template list                                  # 可用的模板仓库
ifg repo template options --kind gitignores              # 可用模板键名
ifg repo template set -R yourname/demo --enable          # 标记/取消模板（管理员）
ifg repo read-dir -R yourname/demo --ref main              # 列出分支/标签/SHA 下目录
ifg repo read-file -R yourname/demo "docs/a b.md" --ref refs/tags/v1 --output out.md
ifg repo gitignore view rust                               # 模板内容（`license` 同理）
ifg repo list --visibility public --no-archived --fork=false
ifg repo list --language Rust --no-archived             # 匹配已索引的源文件
ifg repo view yourname/demo --branch release/next --web
ifg repo create docs --homepage https://example.org/docs
ifg repo edit yourname/docs --clear-homepage
ifg repo fork group/demo --fork-name demo-fork --default-branch-only --clone
ifg repo clone yourname/demo-fork --upstream-remote-name group
ifg repo create demo --source . --push --remote ironforge  # 发布已有本地仓库
ifg browse -R yourname/demo --file "docs/a b.md" --ref main --lines 3-7 --no-browser
ifg repo rename demo2 --yes                              # 重命名并提示 git remote set-url
ifg repo archive --yes && ifg repo unarchive --yes       # 归档只读，管理员可解除
ifg repo sync --fork -b main                             # 服务端 Fork 从上游快进
ifg repo collaborators list -R yourname/demo            # 直接协作者及用户/记录 ID
ifg repo collaborators add alice --permission read -R yourname/demo
ifg repo collaborators set alice --permission write -R yourname/demo
ifg repo collaborators remove alice -R yourname/demo   # 交互确认；脚本可加 --yes
ifg repo deploy-key list -R yourname/demo               # 仓库部署密钥（管理员）
ifg repo deploy-key add ~/.ssh/deploy.pub --title ci -R yourname/demo   # 默认只读，--allow-write 才允许推送
ifg ruleset list -R yourname/demo                       # 分支/标签保护规则（不是 GitHub ruleset）
ifg ruleset check main -R yourname/demo                 # 只读推送预检：allowed / denied / unknown
ifg ruleset view 1 --kind branch -R yourname/demo       # ID 按类型区分；标签规则用 --kind tag
ifg issue list -R yourname/demo
ifg pr checkout 12 --worktree ../wt-12 --branch review-12  # 在独立工作树检出同仓或 fork PR；分支已删时走 refs/pull
ifg pr checkout https://forge.example.com/alice/demo/pull/12 --detach
ifg pr view 12 --comments                              # 含行内评审评论
ifg pr create -t "标题"                                 # head 默认当前分支，未推送会拦截
ifg pr create -t "标题" --body-file body.md --reviewer alice --milestone v1 --dry-run
ifg pr edit 12 --title '新标题' --ready               # 修改标题并标记为可评审
ifg pr edit 12 --milestone v1 --remove-label wip --add-assignee @me  # 里程碑、增量标签/指派与 base（--base）
ifg pr close 12 && ifg pr reopen 12                    # 关闭、重新打开
ifg pr comment 12 -b '请检查测试结果'                   # 提交普通评论
ifg pr comment 12 --edit-last -b '更新后的评论'            # 编辑自己最新的普通评论（--delete-last/--create-if-none）
ifg pr comment 12 -b '这里要改' --path src/a.rs --line 10 --suggestion 'let x = 1;'  # 行评论或代码建议
ifg pr resolve 12 7 --reopen                           # 解决或重开行内线程
ifg pr suggestion preview 12 9                         # 在服务端预览建议应用计划；pr suggestion apply 应用
ifg pr diff 12 --patch | git apply                     # 可供 git apply 使用的统一补丁（二进制/截断会失败）
ifg pr diff 12 --name-only                             # 仅列出改动文件路径
ifg pr reviews 12                                      # 查看评审及普通评论
ifg pr reviewers add 12 alice                          # 请求评审；也可 list / remove
ifg pr queue list                                      # 合并队列；也支持 add / remove
ifg pr queue add 12 --expected-head <SHA>              # 绑定预期头提交入队；头提交变化时条目失败并说明原因
ifg pr revert 12 --mainline 1                          # 在新分支上回退已合并 PR 并创建回退 PR（不写默认分支）
ifg pr merge 12 --disable-auto                         # 关闭自动合并
ifg pr checks 12                                       # 成功返回 0，失败返回 1，待定返回 8
ifg pr merge 12 --squash --expected-head <SHA>         # 仅当头提交仍是已审查的完整 SHA 时合并；被推进时返回 409 REF_ADVANCED，不自动重试
ifg pr readiness 12                                    # 合并前预检：冲突文件、保护规则、缺哪些检查；--json 里的 ready 为 true/false/null，退出码恒为 0
ifg pr update-branch 12 --expected-head <SHA>          # 把基线分支合入 PR 头分支；头提交移动返回 409 REF_ADVANCED，有冲突返回 409 MERGE_CONFLICTS
ifg commit create --branch main --expected-sha <SHA> -m '批量改动' --files ops.json   # 无需检出：一次提交多个文件改动（create/update/delete/move）
git diff | ifg commit apply-patch --branch fix --expected-sha <SHA> --patch-file -   # 把统一 diff 作为一个提交
ifg commit cherry-pick <SHA> --branch release --expected-sha <TIP> --dry-run          # 只预演；revert 同理
ifg branch delete feature/old --expected-sha <SHA> --yes                              # 删分支（默认分支、受保护分支、有开放 PR 的分支会被服务端拒绝）
ifg ci logs 7 --follow                                 # WebSocket 流式日志（断线自动续传；无 WS 时退回轮询）
ifg ci logs 7 --failed                                 # 分段输出每个失败 job 的完整日志（保留 ID、名称、原因）
ifg ci view 7 --log-failed                             # 每个失败 job 的有界失败摘要
ifg ci view 7 --job build --log                        # 单个 job 的完整脱敏日志（头部/选择规则/退出码同 ci logs）
ifg ci view 7 --attempt 2 --json                       # 冻结的历史尝试（整条重跑或单作业重跑）
ifg ci view 7 --web                                    # 在浏览器打开流水线页面
ifg ci runs --commit <完整SHA> --event push --workflow <id> --user alice --created 2026-12-22  # 合并筛选后再分页
ifg ci delete 7 --yes                                  # 删除已完成运行及其全部制品（运行中拒绝）
ifg ci environment list                                # 部署环境与审批门禁（写入需管理员）
ifg ci retention show                                  # 制品/缓存保留策略
ifg ci retention preview                               # 只预览过期资源不删除
ifg ci retention set --artifact-days 30 --cache-days 14
ifg secret import --file secrets.env                   # 先校验完整 dotenv；明文绝不输出
ifg cache list --ref main --created 2026-12-22        # 包含独占和共享项
ifg ci run --ref refs/heads/main --wait --timeout 600  # 触发并等待；也可传提交 SHA
ifg ci wait 7 --timeout 600                            # 等待已有流水线
ifg ci watch 7 --compact --timeout 600                 # stderr 纯文本进度；stdout 与 ci wait 相同输出终态 JSON；compact 省略成功 job
ifg ci retry 7 --failed                                # 逐个仅重跑失败 job；--job <ID|唯一名称> 重跑单个；不退化为整条重跑
ifg ci play 7 deploy                                   # 启动人工 job（环境审批仍用 ci approve）
ifg ci artifacts 7 -R yourname/demo                    # 列出流水线制品（ID、名称、大小、作业）
ifg ci download 7 report.txt --dir ./out -R yourname/demo  # 按 ID 或精确名称流式下载到目录；不加 --clobber 不覆盖已有文件
ifg ci download 7 --pattern '*.txt' --dir ./out -R yourname/demo  # glob 批量下载；同名制品拒绝、不穿越不覆盖
ifg ci artifact delete 7 report.txt --yes -R yourname/demo  # 删除该流水线的单个制品（按 ID 或精确名称）
ifg secret set DEPLOY_TOKEN --file ./token.txt -R yourname/demo  # 值仅来自文件/stdin/隐藏输入，任何输出都不回显
ifg secret list -R yourname/demo                       # 仅显示 Secret 名称与时间
ifg variable set MODE prod --environment production -R yourname/demo  # 普通配置；环境作用域覆盖仓库作用域
ifg variable get MODE --environment production -R yourname/demo
ifg variable delete MODE --environment production --yes -R yourname/demo
ifg cache list -R yourname/demo                        # 仓库管理员操作；显示缓存 ID、key SHA-256 与大小
ifg cache delete 4 --yes -R yourname/demo               # 仓库管理员操作；Runner 令牌会被拒绝
ifg workflow list                                      # 仓库的「工作流定义」（标识、来源、触发器、启停）——不是运行记录；运行记录用 `ci runs`
ifg workflow view .gitea/workflows/ci.yml              # 单个定义：声明的输入及类型、作业、启停状态；重名时拒绝，请传标识
ifg workflow run release --input target=staging        # 手动运行一个工作流（需 `on: workflow_dispatch`）；打印可交给 `ci wait` 的流水线编号；未声明或类型错误的输入在运行前拒绝
ifg workflow disable release --yes                     # 停用其触发器（默认需确认）；状态按仓库持久化，跨推送保留
ifg workflow enable release                            # 重新启用触发器
ifg events list -R yourname/demo --since 40            # 仓库事件：读一次 --since 之后的事件，next cursor 在 stderr
ifg events watch -R yourname/demo --jsonl              # 跟随事件日志：每行一条事件 JSON，断线重连、去重、Ctrl-C 正常退出
ifg label create bug -c ff0000 -d "坏了"                # 标签
ifg milestone create v1 --due 2026-12-31               # 里程碑
ifg issue edit 3 --label bug --milestone v1 --assignee alice
ifg doctor                                             # 一条命令自检：主机/令牌/权限/版本/流式
ifg capabilities -R yourname/demo --has discovery         # 服务端契约版本与能力列表；--has 只返回退出码（0 有 / 1 无）
ifg schema pr merge                                    # 命令树的 JSON 描述（参数、--json 支持、读写副作用）；无需登录
ifg mcp config --client claude-code                    # 打印 MCP 客户端配置（不含令牌，需自行导出 IRONFORGE_PAT）
ifg mcp doctor                                         # 自检 MCP 服务能否在本机使用（服务端声明、二进制、IRONFORGE_PAT）；不运行服务
ifg status                                             # 当前分支的 PR + 最近流水线
ifg status --all --json                                # 跨仓汇总：分派 Issue、待评审、我的开放 PR、失败/待处理 CI、未读通知（无需 Git 工作区）
ifg issue status --org acme                            # 某组织内分派给我的 Issue
ifg search "登录 超时" --type issue                      # 全局搜索（repo / issue / wiki），旧形式不变
ifg search issues "超时" --state open --label bug       # 按类型搜索，只带该类型支持的筛选；另有 repos / prs / wiki
ifg search prs "重试" --state merged --author @me       # 只查已合并 PR：merged 与 closed 不同，也不会和同编号 Issue 混淆
ifg search prs --review-requested @me --checks pending # 待我评审且头提交 CI 待定的 PR；--checks 取 pending/success/failure
ifg search issues --no-assignee --no-label             # 无负责人且无标签的 Issue
ifg search issues --include-prs --visibility public --language Rust  # 代码索引含 Rust 的公开仓库中的 Issue 和 PR
ifg search -- code                                     # 查询词与子命令同名时用 `--` 转义
ifg search commits "修复" --ref main --path src/        # 单仓库提交搜索（需 -R 或在仓库内）；--path 用 git 的历史简化
ifg search commits --owner acme --committer-name "Build Maintainer"  # 精确匹配 Git 提交者名称
ifg search code "needle" --language rust               # 默认分支索引（需 -R 或在仓库内）
ifg search code "needle" --ref topic --path src/       # 在指定 Git 树中按字面文本搜索
ifg context repo                                       # AI 上下文：仓库摘要（--json 原样输出服务端对象）
ifg context tree src --ref main                        # 文件树单页；带 --cursor 续页
ifg context search "重试" --limit 10                    # 代码搜索（仅默认分支）
ifg context map src --budget 2000                        # 仓库代码地图：按重要性排序的文件与声明（预算 64–32000 token，默认 4000）
ifg context symbols Greeter                              # 符号定义查找（精确匹配在前，前缀候选标 [name_match]）
ifg context symbols --path src/lib.rs                    # 列出某文件的全部声明
ifg context index                                        # 重建默认分支的代码搜索与符号索引（需写权限）；--commit 指定提交或分支
ifg context pr 12                                      # PR 上下文聚合对象（服务端默认预算）
ifg context pr 12 --budget 2000                        # 指定服务端预算（token，500–50000）；不带则用服务端默认
ifg context issues --state closed --limit 10           # AI 上下文：Issue 摘要列表（--state open|closed）
ifg context prs --state merged                         # AI 上下文：PR 摘要列表（--state open|closed|merged）
ifg notifications                                      # 通知列表；notifications count 只看未读
ifg notifications prefs list                           # 通知偏好：默认值加上你显式设置的覆盖
ifg notifications prefs set --event push --channel email --off   # 全局关闭；加 -R OWNER/NAME 只针对该仓库（--on 重新打开）
ifg agent create bot --description "CI 助手"           # 创建名下的 agent 账号（<你>-agent-bot）
ifg agent token create <你>-agent-bot --name ci --allow-repo me/demo --allow-ref 'agent/*' --token-file ./bot.token   # 令牌只写入新文件（0600），不打印
ifg draft create agent/42/ --ttl 2h                    # 预留草稿分支目录：推送不触发 webhook/邮件，到期后自动清理
ifg org list                                           # 组织；org members / add-member / remove-member
ifg org create acme -d "Acme 团队"                      # 建组织，成员用 --role 指定
ifg issue create --editor                              # 用 $EDITOR 写标题与正文
ifg pr list -q '{{.number}} {{.title}}'                 # 轻量模板输出（列表逐行渲染）
ifg issue view 3 -q '{{range .labels}}{{.}} {{end}}'    # range 遍历嵌套数组
ifg api users/me --jq '.username' --jq-raw             # 使用系统 jq 处理 GET 响应
ifg wiki create '使用说明' --file README.md -R yourname/demo
ifg wiki view '使用说明' -R yourname/demo
ifg wiki edit '使用说明' --file - -R yourname/demo      # 从 stdin 读取并替换页面内容
ifg wiki edit '使用说明' --file page.md --expected-version '12:34' -R yourname/demo  # 使用之前读取的版本
ifg repo edit -R yourname/demo --description "新描述" --visibility private --default-branch main
ifg wiki history '使用说明' -R yourname/demo
ifg wiki delete '使用说明' -R yourname/demo             # 交互确认；脚本可加 --yes
ifg release create v1.0.0 -n "说明" dist/pkg.tar.gz     # 建 Release 并流式上传
ifg release create v1.1.0 --generate-notes --verify-tag # 按上一个已发布 Release 生成说明并校验标签
ifg release create v1.1.0 --generate-notes --notes-start-tag v1.0.0 -n "前言" --draft --prerelease
ifg release edit v1.0.0 -n "修订说明" --prerelease       # 改发布说明/标记
ifg release delete-asset v1.0.0 pkg.tar.gz --yes         # 按精确文件名删除单个附件（未加 --yes 会确认）
ifg release download v1.0.0 -p 'pkg*'                   # 检查大小及可用的 SHA-256，缺少摘要时警告
ifg release download -p 'pkg*' -D dist                   # 省略 TAG：选择最新已发布正式版（跳过草稿与预发布）
ifg release view                                           # 最新已发布正式版
ifg release download v1.0.0 --archive zip --dir src       # 发布目标提交对应的源码归档
ifg release verify v1.0.0 --json                          # 清单与标签来源报告（不含发布者签名）
ifg release verify-asset v1.0.0 dist/pkg.tar.gz           # 本地文件与发布清单比对
ifg issue list --author alice --milestone v1 --search 超时  # 作者、里程碑与文本筛选
ifg search issues 超时 --milestone v1 --mentions @me --participant alice --archived=false --owner acme
ifg search issues 超时 --owner acme --owner beta         # 跨仓库命名空间范围
ifg search issues 超时 --items --jsonl --fields number,title  # 显式逐条结果 JSONL
ifg search issues 超时 --items --list-fields              # 发现可用的嵌套字段路径
ifg issue template list                                   # 默认分支上发现的 Issue 模板
ifg issue create --issue-template bug-report --attach evidence.txt
ifg issue create -t "后续" --parent 1 --child 2 --blocked-by 3 --blocks 4
ifg issue pin 3 && ifg issue lock 3                     # 置顶；锁定评论
ifg issue develop 3 --base main                         # 创建并关联开发分支（默认 issue-3-<slug>）
ifg issue develop 3 -R team/source --branch-repo team/target
ifg issue develop 3 --checkout                          # 同时获取并在当前工作区检出该分支
ifg issue develop 3 --worktree ../issue-3               # 或检出到独立工作树
ifg issue develop 3 --list                              # 列出已关联的开发分支
ifg issue relation 12                              # 查询父项、子项、阻塞和被阻塞关系
ifg issue relation set-parent 12 3                 # 把 #12 设为 #3 的子项
ifg issue relation add-dependency 12 7             # #12 被 #7 阻塞
ifg issue relation remove-dependency 12 7 --yes
ifg issue relation clear-parent 12 --yes
ifg issue transfer 3 teammate/target --yes              # 转移到其他仓库（未加 --yes 会确认）
ifg board list -R yourname/demo                         # 仓库看板
ifg board view "Sprint 1" -R yourname/demo              # 看板列、卡片与关联 Issue
ifg board card add "Sprint 1" "To Do" --issue 3 --note "修复登录"
ifg board card edit "Sprint 1" 12 --clear-issue         # 解除 Issue 关联（JSON null）
ifg board card move "Sprint 1" 12 --column Done --position 0
ifg board card reorder "Sprint 1" Done 12 13            # 指定该列的完整新顺序
ifg project list -R yourname/demo                       # ifg board 的兼容别名
ifg auth setup-git --host https://your-forge.example.com   # git clone/push 免密
```

创建 Issue 时，`-T/--issue-template` 支持模板名、唯一文件名或完整仓库路径。创建 PR 时，`-T/--pr-template FILE` 读取本地文件，`--repo-template` 读取目标仓库默认分支上的模板。PR 模板与显式正文互斥，Issue 的显式正文仍可覆盖模板内容。可用 `--editor` 编辑预填内容。恢复时沿用原输入，`--recover` 不能再指定模板。

这两个命令的 `--template '{{.number}}'` 与 `-q` 用于格式化输出。无占位符的歧义参数会在创建前被拒绝。如需输出固定文本，请用 `--output-template 'created'`。

Wiki 编辑要求服务端支持版本保护。未指定 `--expected-version` 时，ifg 在提交前读取最新版本，仅保护这次读取之后的并发修改；若正文基于更早的读取，请从 `ifg wiki view --json` 保存版本并显式传入。`repo edit` 同样支持 `--expected-version`。旧版服务端不提供版本时，ifg 会拒绝无保护的更新。

`pr comment` 不带 `--path` 时提交带正文的普通评审（`action=comment`），可通过 `pr reviews` 查看；`--edit-last`/`--delete-last` 只修改/删除本人最新的普通评论（`--delete-last` 需 `--yes` 或确认，`--no-input` 未带 `--yes` 时退出码 2），忽略他人评论与行内审查线程；`--create-if-none` 仅在还没有普通评论时创建，已存在时输出 `created:false`。带 `--path` 与 `--line`（可选 `--start-line`、`--side`/`--start-side`、`--suggestion`）时提交文件行内评论，`--reply-to` 回复已有行内评论。`pr resolve <PR> <评论ID> [--reopen]` 解决或重开线程，`pr suggestion preview|apply <PR> <评论ID>...` 在服务端预览（不写入）或应用建议；预览需要服务端提供预览路由，旧服务端返回 404 且不会应用任何内容。行内评论仍由 `pr view --comments` 查看。

`--editor` 支持带参数的 `VISUAL` 或 `EDITOR`，例如 `EDITOR='code --wait'`；含空格的程序路径需加引号，例如 `EDITOR='"/path with spaces/editor" --wait'`。命令直接启动程序而不经过 shell，不会展开变量、管道或重定向；可执行文件路径本身含空格时也可单独指定完整路径。

`ifg api <path> --jq '<表达式>'` 使用 PATH 中的 `jq` 处理 GET 的 JSON 响应，`--jq-raw` 输出未加引号的字符串；缺少 jq、响应不是 JSON 或表达式出错时返回非零。`--paginate --jq` 将各页合并为数组后再执行表达式。支持 `--json` 的命令也可使用全局 `--fields A,B`（字段投影，缺失为 `null`；支持 `user.login` 等嵌套路径并生成嵌套对象；隐含 JSON）、`--jq '<表达式>'`（对同一 JSON 运行 jq）、`--jsonl`（每条一行紧凑 JSON，空数组无输出）、`--items`（仅搜索列表：对合并后的 `results` 数组而非分页包络套用结构化渲染，使每条结果可以逐条投影并输出 JSONL）、`--list-fields`（或 `--fields ?`：打印可用的点分字段路径）与 `--strict-fields`（任一请求路径缺失时在写出前失败）。这些模式与 `-q/--template` 按 `docs/json-compatibility.md` 互斥。`events watch --jsonl` 仅支持流式 JSONL。

`ifg api` 默认输出服务端原始字节，不追加换行，**不做**终端控制字符清洗（它的用途是管道给 jq 或重定向到文件）。显式使用 `--json` 或 `--template` 时会解析 JSON，非 JSON 响应返回非零，合法空响应按 `null` 处理；模板对数组逐项渲染。其余子命令会剥离 `ESC` 等控制序列，避免仓库里的正文劫持终端；直接查看不受信任的原始响应时请走 `--jq` 或 `| cat -v`。

**原始 API 选项（`ifg api`）。** 原脚本保持可用：默认方法仍是 GET，`-f/--field` 的值仍为字符串，`--input` 的 JSON 正文规则不变，默认仍原样输出响应字节。新增选项均为显式启用：

| 选项 | 兼容性与行为 |
| --- | --- |
| `<path>` | 相对 `/api/v1/`；容忍前导 `/` 与 `api/v1/` 前缀。`{owner}`、`{repo}`、`{branch}` 从 `-R`/当前检出解析，并按路径段百分号编码（含 `/` 的分支保持单段 `%2F`）。父目录段、协议 URL、反斜杠与片段在发请求前以退出码 2 拒绝。 |
| `-X/--method` | 默认 GET；加字段**不会**自动切到 POST，需显式传 `-X POST`/`PATCH` 等。 |
| `-f/--field KEY=VALUE` | 可重复的字符串字段；GET 追加查询参数，其他方法生成字符串 JSON 对象。重复键会被拒绝。 |
| `-F/--typed-field KEY=VALUE` | 字面量 `true`/`false`/`null` 与十进制 i64 整数转换类型，其余保持字符串；`@file` 与 `@-`（stdin）按字符串读取文件/文本内容。用 `key[sub]=value` 嵌套对象，用重复 `key[]=value` 建数组（空 `key[]` 生成 `[]`）。GET 只接受标量字段并转为查询文本（`null` 发送 `null`），嵌套容器在请求前拒绝。重复键/类型冲突以及多处读取 stdin（`--input -` 或多个 `@-`）在读取 stdin 和发请求前以退出码 2 拒绝。 |
| `--input FILE` | 保持原规则：仅非 GET，不能与 `-f`/`-F` 同用；JSON 正文；`-` 读 stdin。`-H 'Content-Type: …'` 可覆盖默认 `application/json`。 |
| `-H/--header NAME: VALUE` | 可重复的请求头。认证/会话、`Host`、分帧和 `Idempotency-Key` 头保留给 ifg，传入会以退出码 2 拒绝。请求头值与正文不写入日志，错误不回显请求头值。 |
| `-i/--include` | 输出 HTTP 状态行、响应头和空行，再接原始正文；与 `--silent` 同用只输出状态行和响应头。不能与 `--json`、`--template`、`--jq`、`--paginate`、`--slurp` 或生效的 `--cache` 同用。 |
| `--silent` | 不输出正文（`--include` 时也不输出正文）；不带 `--include` 时 stdout 为空。不能与 `--jq`、`--template` 同用；与 `--json`、分页、缓存同用时仍执行但不输出。 |
| `--paginate` | 仅 GET；保留 `data`+`pagination.has_next` 的数组合并行为，支持纯单页数组，以及显式 `items`+`next_cursor` 游标分页。空页或重复游标会向 stderr 告警并停止，不会死循环；超过 200 页报错；中途某页失败返回非零且 stdout 不输出半成品。不会把任意 JSON（包括搜索 `results`/`total` 包络）猜成下一页。 |
| `--slurp` | 需与 `--paginate` 同用；输出按页分组的数组 `[[…],[…]]`（单页数组输出 `[[…]]`）。不能与 `--jq`、`--template`、`--include` 或生效的 `--cache` 同用。 |
| `--jq/--jq-raw` | 仅 GET；`--paginate` 时接收合并后的数组；`--slurp` 拒绝；不能与 `--silent`、`--template`、`--include` 同用。 |
| `--cache DURATION`、`--no-cache` | 显式启用本地缓存，位于配置目录下，只缓存无凭据的匿名公开 GET 200 成功响应（未配置且未发送令牌）。支持 `30s`、`60m`、`1h`、`7d`、`250ms` 及 `1h30m`。携带凭据（包括令牌或 API 密钥查询参数）、`Cookie`、非表示类的自定义头，或响应带 `Set-Cookie`、`Cache-Control: no-store/private/no-cache/max-age=0`、`Pragma: no-cache`、未跟踪的 `Vary` 时直接绕过。缓存键包含实例、路径、规范化查询、`Accept`/`Accept-Language`/`Accept-Encoding`/`Origin` 以及服务端在 `Vary` 中声明的 CORS 预检头，以及配置目录；单条上限 4 MiB、总上限 16 MiB，原子写入并清理过期条目。`--no-cache` 跳过读写并覆盖 `--cache`。缓存不改变写请求的重试与幂等规则。 |

输出与分页兼容矩阵：

| 组合 | 结果 |
| --- | --- |
| `--json` / `--template` + `--paginate` | 仍为合并后的项数组 / 对合并后的每项应用模板。 |
| `--json` + `--paginate --slurp` | 按页分组的数组。`--template` + `--slurp` 以退出码 2 拒绝。 |
| `--jq` + `--paginate` | jq 接收合并数组；`--jq` + `--slurp` 退出码 2。 |
| `--include` + 非分页 GET/POST | 状态行/响应头 + 正文；`--include --silent` 只输出响应头块。 |
| `--include` + `--json`/`--template`/`--jq`/`--paginate`/`--cache` | 发请求前退出码 2。 |
| `--silent` + 输出选项 | 普通 `--silent` 不输出；与 `--include` 只输出响应头；`--silent --jq/--template` 退出码 2；`--silent --json/--paginate` 仍校验并请求但不输出。 |
| `--cache` + `--include`/`--paginate`/`--slurp` | 发请求前退出码 2；`--no-cache` 关闭缓存。缓存命中也执行与网络响应相同的 `--jq`/`--json`/`--template`/原始输出转换。 |

```sh
# 旧脚本保持可用
ifg api users/me --jq '.username' --jq-raw
ifg api repos/alice/demo/issues -f state=open --paginate
ifg api repos/alice/demo/issues -X POST -f title='启动崩溃' -f body='复现步骤'

# 新功能：占位符、请求头、include/silent
ifg -R alice/demo api 'repos/{owner}/{repo}/branches' -H 'Accept: application/json' -i
ifg -R alice/demo api repos/alice/demo/issues -X POST -F title='Typed' -F 'labels[]=bug' -H 'X-Trace: 123'
ifg -R alice/demo api 'repos/{owner}/{repo}/issues' -X POST -F title=Example -F body=@main.rs
printf 'from stdin' | ifg -R alice/demo api repos/alice/demo/issues -X POST -F title=Example -F body=@-
ifg -R alice/demo api repos/alice/demo/issues -f state=all --paginate --slurp
IRONFORGE_URL=https://forge.example.com ifg api repos/explore --cache 30m
ifg api repos/explore --cache 30m --no-cache   # 跳过缓存读写，强制走网络
```

不支持的服务端行为：响应既不是 JSON 数组、`data`+`pagination.has_next`，也不是 `items`+`next_cursor` 时，`--paginate` 返回退出码 1 并给出不支持的分页形状，stdout 不输出半成品；搜索 `results`/`total` 包络归属 `ifg search`。服务端忽略 `cursor`/`page` 时会反复返回同一页，直到重复游标/空页停止条件或 200 页上限触发，ifg 会停止并告警而不是死循环。缓存完全在本地生效，不需要服务端支持；需要认证或禁止缓存的路由总是绕过，HTTP 错误保持既有退出码（401/403 → 4，404 → 8，其余 → 1）。

`ifg status --json` 返回聚合对象：`repository` 为 `OWNER/NAME`，`branch` 为当前分支，`pull` 为匹配的 PR 原始对象（没有时为 `null`），`runs` 为最近最多 5 条分支流水线的原始对象数组，`scanned_runs` 为本次检查的流水线条数（最多扫描最近 500 条）。`--template` 可读取同一对象，例如 `ifg status -q '{{.branch}}: {{range .runs}}{{.id}} {{end}}'`。普通分支按短分支名或 `refs/heads/` 匹配，同名 `refs/tags/` 不会计入。通过 `ifg pr checkout` 检出时，使用当前主机和仓库对应的检出记录识别开放的 PR，按 PR 头提交 SHA 匹配目标仓库的流水线，包括 fork PR。找不到开放 PR 的头提交时，流水线列表为空。

**发布制品。** `ifg release verify TAG --remote` 会要求 IronForge 逐件读取存储内容并计算摘要，不增加下载计数。默认只检查清单和标签。两种模式都不证明发布者身份。只返回元数据的旧服务端无法完成远端校验。

`release create` 和 `release upload` 在写入前检查全部本地文件并拒绝批内同名文件。网络失败时先用 `release view TAG` 核对成功项，重试未完成的文件。同名同内容重试会在核验远端后跳过。覆盖使用 `release upload TAG FILE --clobber`，需要服务端支持按当前 ID 条件替换。若记录发生变化或有歧义则拒绝，不会先删除旧文件。历史重名可从 `release view` 读取 ID，再执行 `release download TAG --asset-id ID`、`release verify-asset --tag TAG --asset-id ID FILE` 或 `release delete-asset TAG --asset-id ID`。

`ifg release create --json` 和 `--template` 都支持携带附件；指定附件时，结果对象的 `assets` 数组包含本次上传的附件原始字段。进度写入 stderr，stdout 只在全部成功后输出一次结果。若上传失败，命令返回非零，stderr 会保留已创建的 Release 编号，Release 和已上传的附件不会自动删除。

**发布目标和标签。** 用 `release edit --target` 固定草稿发布的目标提交。用 `release delete --cleanup-tag` 显式请求条件清理标签。默认删除发布时保留标签。具体规则和失败恢复见[发布目标与标签清理](docs/p2-release-targets.md)。

**Issue 与 Release 工作流。** `issue lock` 后只有具备仓库写权限的用户可以发表评论；`pin`/`unpin`、`lock`/`unlock`、`transfer` 与 `develop` 都需要写权限。`issue transfer` 接受 `OWNER/REPO` 或同属主下的 `REPO`，要求源仓库与目标仓库两端都有写权限，在目标仓库分配新编号，并让旧编号重定向到新位置（`original_repo_id`/`original_number` 记录来源）。若 Issue 位于看板卡片、被协作任务引用、存在已关联的开发分支，或带有目标仓库缺失的标签/里程碑，则返回 409 `ISSUE_TRANSFER_BLOCKED`，绝不静默丢数据；同名标签与里程碑会重映射，评论、表情、指派、工时与附件（含评论附件）随 Issue 迁移。`issue develop` 从 `--base`（默认仓库默认分支）创建分支并建立关联，默认名称为 `issue-<number>-<slug>`，分支已存在时报错；`--list` 列出已关联分支。`--branch-repo OWNER/REPO` 选择同一服务端的分支仓库，基线从该仓库解析，调用者需要两端写权限。列表只显示调用者有权读取的仓库中的关联分支，跨仓条目标出真实仓库，检出直接从该仓库获取。 `--checkout` 会获取创建的远程分支并在当前工作区检出，`--worktree PATH` 则检出到独立工作树；两者都会拒绝已有非工作树目录、被占用分支、脏工作区或分叉更新，若远程已创建但本地检出失败，错误会说明服务端已创建的分支和恢复命令。`release delete-asset` 在标签对应的 Release 内按文件名精确匹配：零个匹配返回未找到，多个匹配因歧义拒绝，仅删除命中的那一个附件。`release create --generate-notes` 会在写入前生成可复现的说明（按提交时间倒序、再按 SHA 排序）：范围为 `--notes-start-tag..目标`，未指定时为最近一个已发布（非草稿）Release 到目标；首个版本列出目标可达的全部提交，没有新提交时给出明确的 “No changes since …”。`-n`/`--notes-file` 会作为前言拼接在生成说明之前，`--notes-start-tag` 必须与 `--generate-notes` 同用，`--verify-tag` 在标签不存在时于生成说明或写入前以退出码 8 中止；`--draft`/`--prerelease` 可与以上选项任意组合。省略 `--target` 时，`--verify-tag` 或 `--notes-from-tag` 会以标签对应的提交生成说明并创建发布，其他情况使用仓库默认分支。`--target REF|SHA` 解析并记录精确提交，`--notes-from-tag` 读取附注标签说明（轻量标签取提交说明；需要标签来源接口），`--fail-on-no-commits` 在上一个已发布 Release 之后生成说明为 0 个新提交时拒绝创建。`release list` 支持 `--exclude-drafts`/`--exclude-pre-releases` 过滤与 `--order asc|desc` 排序后再按 `--limit` 截断；`release view`/`download`/`verify` 省略 TAG 时跨全部分页选择最新已发布正式版（跳过草稿与预发布，同一时间按数字 ID 决定），显式 TAG 精确匹配。`release download` 另支持 `--dir`、`--output FILE`（`-` 将校验后的字节写到 stdout）、`--skip-existing`、可重复 `--pattern`、`--archive zip|tar.gz`（从发布目标解析出的提交流式下载并要求 `x-commit-sha`）与 `--timeout SECONDS`；同名制品、不安全或 Windows 保留文件名、软链接目标、空匹配、超时与哈希不一致会失败且不留下临时文件、不改动已有文件，部分失败保留已成功文件。`release verify` 报告清单问题（缺失/非法摘要、同名冲突）、标签来源状态和退出状态，`release verify-asset FILE...` 校验一个或多个本地文件与发布清单；两者即使校验失败也在 stdout 输出 JSON 报告，默认仅验证摘要和标签，指定 `--require-attestation` 并提供信任文件可强制要求受信签名，缺失摘要、目标/制品不存在、同名冲突或摘要不匹配时退出非零。缺少这些接口的旧服务端会得到明确提示（HTTP 404 时退出码 8 并提示升级）。以上命令均支持 `--json`/`--template`；`issue transfer` 与 `release delete-asset` 未带 `--yes` 时会交互确认，`--no-input` 且未带 `--yes` 时拒绝执行。

**Issue 关系。** 只接受同一仓库内的 Issue 编号。每个 Issue 最多有一个父项，可以依赖多个 Issue，父子关系与依赖关系分别检查环。需使用支持关系接口的新版 IronForge。可从 `ifg issue relation 12 --json` 读取 `updated_at`，写入时传入 `--expected-updated-at` 拒绝过期版本。四个写命令均支持 `--idempotency-key`。跨仓转移前请先解除所有相关关系。关闭 Issue 会保留关系。

**Issue 文档与链接。** 用 `ifg issue artifact create 42 --title '发布清单' --format markdown --body-file checklist.md` 创建文档，也可以用 `--body` 传入正文或用 `--body-file -` 从标准输入读取 UTF-8 文本。创建链接时用 `--url https://example.org/runbook` 代替正文。标题上限 256 字节，文档上限 32 KiB，链接上限 2048 字节。链接只接受不含凭据的 HTTP(S) 绝对地址，服务端只保存地址。用 `issue artifact list 42` 查找 ID，`issue artifact view 42 ID --version 1` 读取历史版本，`issue artifact edit 42 ID --expected-version 1 --title '新清单'` 保存新版本。版本过期会返回冲突。创建和编辑支持 `--idempotency-key`。

用 `ifg issue artifact download 42 --dir notes` 批量导出，指定单个 ID 时可用 `--version N --output -` 将历史正文或链接地址写入标准输出。默认拒绝覆盖已有文件。用 `--skip-existing` 跳过已有文件或用 `--clobber` 显式覆盖普通文件。

先用 `issue artifact history 42 ID` 查看版本。若当前版本为 2，执行 `issue artifact edit 42 ID --expected-version 2 --restore-version 1 --yes` 会将第一版内容保存为第三版。用 `issue artifact delete 42 ID --expected-version 3 --yes` 移入回收站，用 `issue artifact list 42 --deleted` 查找删除后的版本，再用 `issue artifact restore 42 ID --expected-version 4 --yes` 恢复。

**Issue 协作与附件。** `issue create`、`issue edit`、`issue list`、`issue comment` 与 `search` 中的 `@me` 在每次调用内共用一次缓存的 `GET /users/me`；缺少令牌、匿名调用或没有 `user` scope 的仓库受限 PAT 会明确以退出码 4 失败，绝不静默丢弃或放宽筛选。`issue create` 支持重复 `--assignee` 与 `--milestone`（标题或本仓库数字 ID）；重名/未知负责人和跨仓里程碑 ID 会在创建前报错。创建或编辑 Issue 时，若指定关系参数，ifg 会在写入前确认服务端支持修改关系。旧服务端未声明支持时，命令报错并停止。创建命令支持关系快捷参数 `--parent`、可重复的 `--child`、`--blocked-by`（阻塞新 Issue 的 Issue）与 `--blocks`（被新 Issue 阻塞的 Issue）；服务端在同一事务中创建 Issue 与全部关系，非法目标或环路不会留下新 Issue。`issue template list` 发现默认分支模板，`issue create --issue-template NAME` 用模板预填标题、正文、标签与负责人（显式参数优先）。`issue edit` 支持一个或多个编号，并区分未指定、显式清空与替换：`--label` 仍为整体替换，新增 `--add-label`/`--remove-label`/`--clear-labels`、`--add-assignee`/`--remove-assignee`/`--clear-assignees`、`--remove-milestone` 以及关系参数（`--parent`、`--remove-parent`、可重复的 `--add-child`/`--remove-child`、`--add-blocked-by`/`--remove-blocked-by`、`--add-blocks`/`--remove-blocks`），提交原子服务端修改。冲突参数在发出请求前以退出码 2 拒绝；每次修改带版本保护，并发改动返回 409 而不会静默覆盖，关系修改在仓库锁内做防环检查。多个编号或 `--dry-run` 输出逐项结果，部分失败返回非零且不隐藏已成功项。`issue comment` 支持 `--body-file -`（标准输入）、`--edit-last`（加 `--create-if-none` 时在你尚无评论时新建）与 `--delete-last`（确认或 `--yes`），编辑/删除只定位当前账号自己的最新评论。`issue create` 与 `issue comment` 的 `--attach FILE` 会在写入前校验全部文件，在 Issue/评论创建后上传，并报告 `completed`、`incomplete` 与 `recovery` 步骤（部分失败时 `ok: false`、退出非零但保留已完成项）；`issue attachment --comment` 用于评论附件的列表、上传、查看与下载。`issue attachment` 与 `pr attachment` 提供 `list`、`upload`、`view`、`download` 和 `delete`。例如 `ifg pr attachment list 123 --comment` 使用行内评审评论 ID。删除需要确认或 `--yes`。上传和下载校验大小、类型、文件名，目标已存在时需 `--clobber`。`label clone <源仓库>` 克隆到 `-R` 目标仓库，默认跳过同名标签，`--overwrite` 才更新，`--dry-run` 仅预览。多编号 `issue edit`、带 `--attach` 的 `issue create`/`comment` 与 `label clone` 不接受 `--idempotency-key`；单编号附件上传在体积满足服务端幂等缓冲时会发送该键。

**仓库看板。** `ifg board`（以及兼容别名 `ifg project`）管理现有看板模型中仓库级看板：`list`、`view`、`create`、`edit`、`delete`、`column list/create/edit/delete` 和 `card list/add/edit/move/reorder/delete`。暂不支持组织级 Projects、自定义字段与跨仓库看板。看板、列、卡片选择器接受数字 ID 或精确名称（卡片为备注文本）；同名歧义时以退出码 2 失败并列出候选 ID，写操作不会猜测目标。位置从 0 开始并与网页一致：省略 `--position` 时追加到目标列末尾，`reorder` 需要恰好列出该列全部卡片一次并按期望顺序提交。`--issue NUMBER` 通过现有 Issue 查询在目标仓库内把编号解析为数据库 ID 后再发送（不发送仓库内编号）；`card edit` 未传 Issue 选项时不发送该字段，`--clear-issue` 发送 JSON `null`，`--issue` 重新关联。删除看板或列会在 stderr 列出受影响的卡片并要求确认（`--yes` 可跳过；`--no-input` 且无 `--yes` 会在任何写入前以退出码 2 拒绝）。读取与写入的结构化输出保留服务端字段，删除返回小对象（`deleted`、`id`，以及适用的 `columns_deleted`/`cards_deleted`；交互取消时输出 `deleted: false`）。看板路由不支持 `--idempotency-key`，该参数会在发请求前被拒绝。

CI 的取消、重试、审批、删除、查看/筛选、环境、保留策略、CI 制品列表/下载/删除、Secret（含批量导入）、Variable、缓存、PR 评审、组织成员操作、通知操作、仓库设置修改和认证状态列表均支持 `--json` / `--template`。`notifications count --json` 返回 `{"unread_count": N}`。机器输出的 stdout 只含结果，其他提示不会混入其中。输出写入失败返回非零；管道消费者提前退出产生的 BrokenPipe 仍按正常结束处理。

以下命令不支持结构化输出，携带 `--json` / `--template` 会在执行前返回用法错误：`auth login/logout/token/git-credential/switch/setup-git`、`repo clone/delete/set-default`、不带 `--fork` 的 `repo sync`（`--fork` 支持 `--json`/`--template`）、`browse`、`alias set/delete`、`config set`、`pr checkout/diff`、`ci logs`、`release upload/download/delete`、`label delete`、`milestone delete`、`extension install/exec/remove/create/upgrade`（`extension list` 支持）、`version` 和 `completions`，以及使用 `--web` 的命令。

`pr checkout` 接受编号、同主机 URL 或分支名。`--branch NAME` 指定本地分支（默认 `pr-<编号>`），`--detach` 检出 detached HEAD，`--worktree PATH` 创建或重入独立工作树，不影响其他工作树或脏改动。已存在但不是工作树的目录、已被其他工作树占用的分支、已有但无本 PR 标记的分支都会被拒绝；重入只做快进，分叉时报告而不 reset、stash 或覆盖。检出标记记录精确的主机/仓库/PR（detached 工作树使用每工作树 Git 配置）。`pr checkout` 优先获取当前源分支；分支或 fork 已删除时，会从 PR **目标仓库**获取 `refs/pull/<编号>/head`。旧服务端若未发布 fork PR 镜像，命令会明确报错，需要保留源分支或升级服务端。当前基线支持通过镜像恢复 Fork PR。

Wiki 的 `edit` 替换整个页面，并使用服务端版本进行并发保护；正文基于较早读取时应显式传入当时的 `--expected-version`。固定基线已修复单条历史版本接口的跨仓库授权问题；`history` 列出当前授权仓库中该页面的历史。旧服务端可能仍受影响，应先更新部署。

`ci artifacts` 列出目标流水线接口返回的制品；`ci download` 与 `ci artifact delete` 会先在同一个流水线的制品列表里解析选择器（数字 ID 或精确名称），因此其他流水线或其他仓库的 ID 会被拒绝；同名制品有多个时必须传 ID。`ci download` 在 `--dir` 不存在时创建目录，先流式写入独占的临时 `.part` 文件，只有字节数与 `Content-Length`（响应带该头时）和制品记录大小都一致后才重命名落盘，失败不会留下半成品；目标文件已存在时需要 `--clobber`。服务端返回的含路径分隔符或 `..` 的文件名会被拒绝。`ci artifact delete` 需要 `--yes`，非交互运行绝不默认同意。

Secret 值只能来自 `--file FILE`（`-` 表示 stdin）、`--stdin`、重定向的 stdin，或终端上的隐藏输入；`--no-input` 会拒绝隐藏输入并提示改传 `--file`/`--stdin`。值不能作为命令行参数传入，也不会出现在输出、JSON、`--template`、日志或错误信息中。Secret 值长度 4–65536 字节；名称必须匹配 `[A-Z_][A-Z0-9_]*`（最多 100 字符），且不能使用 Runner 保留名（`CI`、`IRONFORGE`、`CI_PIPELINE_ID`、`CI_COMMIT_SHA`、`CI_SHA`、`CI_REF`、`CI_EVENT`、`CI_JOB_TOKEN`、`CI_OIDC_TOKEN_URL`、`HOME`、`PATH`）或 `IRONFORGE_CI_OUTPUT_` 前缀。列表需要仓库读权限；写入和删除需要仓库管理员权限。

Variable 是普通、可见的配置。`--environment NAME` 把值限定到指定部署环境的作业，省略表示仓库级。作业运行时优先级为：工作流/作业内配置变量 < 仓库变量 < 环境作用域变量 < Secret，因此与 Secret 同名时 Secret 始终生效。Variable 名称规则与 Secret 相同，值长度 0–65536 字节且不能含 NUL；写入需要仓库管理员，读取需要仓库读权限。`ifg secret`/`variable`/`cache` 遇到这些路由的 404 时会以未找到退出，并提示资源可能不存在或服务端版本较旧尚未提供该命令。

`cache list` 与 `cache delete` 都需要仓库管理员权限，Runner 令牌或 CI 作业令牌不能代替用户令牌。`cache list` 返回缓存 ID、key 的 SHA-256、实际大小与时间戳，会清理已过期或归档文件缺失的元数据，并按文件实际大小修正记录；`cache delete` 先确认条目属于目标仓库且存储路径就是受管理的归档路径，再在 Runner 读写共用的每 key 锁下同时删除文件与元数据。原始缓存 key 不会存储，只保存其哈希。每小时清理任务和 `actions/retention/expired` 会一并清理过期缓存文件与记录。

用 `ifg cache list --key build-linux --ref main` 精确匹配 Runner 用作业环境变量展开 `$VAR` 或 `${VAR}` 后的完整键。请传入展开后的值，CLI 会按字面值处理工作流表达式。CLI 在本地按原样计算 UTF-8 字节的摘要，长度为 1 至 512 字节，保留空格。`-k` 和 `--name` 是 `--key` 的别名，不支持前缀匹配。为避免原文写入命令历史，可用 `--key-hash` 传入完整的 64 个十六进制字符的 SHA-256 摘要。筛选先于 `--limit`。删除仍使用 ID 或已有的批量选项。CI 变量和密钥支持[组织、仓库与环境作用域](docs/p2-ci-scopes.md)，没有个人作用域。

`ci run` 的 ref 由 IronForge 服务端解析，省略时使用服务端默认的 `refs/heads/main`。`ci runs --branch feature` 同时匹配短名和 `refs/heads/feature`，不会计入同名 tag；指定 `--branch refs/tags/feature` 则仅匹配该 tag。`--status`、`--event`（触发类型）、`--commit` 和 `--workflow` 作为服务端查询参数在分页前过滤：`--commit` 只接受完整 40 位 SHA，仅匹配该精确提交（绝不命中同分支的更新提交）；`--workflow` 接受工作流稳定标识（或唯一显示名，重名拒绝猜测）。旧服务端流水线条目缺少 `workflow_id` 时 `--workflow` 会明确报错；忽略 `--commit` 的旧服务端会在本地过滤并提示，绝不返回未过滤结果。`ci wait` 或 `ci run --wait` 只有流水线成功才返回 0；失败、取消、人工门禁、未知状态和超时都返回非零。`ci watch` 共用这些退出码，并在 stdout 像 `ci wait` 一样只输出最终流水线原始 JSON；纯文本进度快照写 stderr（非 TTY 不输出 ANSI/控制动画），`--compact` 省略成功与跳过 job，并为阻塞 job 提示 play/approve 命令。人工门禁可用 `ci view` 查看，或用 `ci play <流水线> <作业>` 放行人工作业；环境审批仍使用 `ci approve`。触发成功后即使等待超时也不会取消流水线，流水线编号会输出到 stderr。

`ci view` 还支持 `--job <ID|唯一名称>`（人类输出只看该作业）、`--log`（输出选中作业的完整脱敏日志，头部、选择错误与退出码复用 `ci logs`；与结构化输出互斥）、`--web`（打开 SPA 流水线页面，不发 API 请求）与 `--attempt N`（查看冻结的历史尝试）。每次整条重跑与单作业重跑前都会保存当前尝试的快照，分别记录来源、日志和制品 ID，绝不拼接不同尝试的结果；没有历史记录的可追溯来源时只把第 1 次视为当前，其他尝试明确报告未知而不猜测。`ci view --log-failed` 优先使用服务端的 `failure_summary`（旧服务端缺失时从日志本地生成同规则摘要），为每个失败 job 输出有界分段，保留 job ID、名称、状态、退出码与错误行；`ci logs --failed` 输出所有失败 job 的完整日志，并用相同头部（ID、名称、状态、退出码）分段，失败但无日志会明确说明。作业选择器（`--job`、`ci play`、`ci approve`）接受 job ID 或精确唯一名称，重名或来自其他流水线的 ID 会在任何写入前拒绝。不带参数的 `ci retry <流水线>` 仍重跑整条流水线；`--job` 只调用一次单作业 rerun 接口；`--failed` 依次对每个失败 job 调用单作业 rerun 接口，并明确报告依赖拒绝、并发状态变化和部分成功结果，绝不退化成整条重试。`ci download --pattern GLOB` 使用 shell 风格通配符（`*`、`?`、`[...]`）选择制品，写入前预检全部目标，选中多个同名制品时拒绝，不加 `--clobber` 不覆盖，拒绝路径穿越名，报告部分失败，并在 `--json` 下输出与单个下载结果对象同形状的数组。`ci delete <流水线>` 需要确认（或 `--yes`；`--no-input` 绝不代为确认）、仓库写权限，运行中的流水线返回 409 要求先取消，删除会移除阶段/作业/审批/全部制品（文件与记录）并写入审计（`ci.pipeline.delete`）；与 `ci artifact delete` 只删单个制品不同，它删除整条运行及其所有制品。

`ci environment list|create|update|delete` 封装 `/actions/environments`：写入需仓库管理员，更新发送合并后的完整配置（不会意外清空审批人），重复或超限的审批配置在请求前本地拒绝，删除先解析环境再确认 `--yes`。`ci retention show|set|preview|cleanup` 封装 `/actions/retention`：`set` 先读当前策略再同时提交两个窗口（1-3650 天），`preview`（GET `/actions/retention/expired`）只预览过期制品/缓存不删除，`cleanup` 走现有 DELETE 并需确认；旧服务端缺少对应路由时明确提示 predate。

`secret import --file FILE`（或不带名称的 `secret set --file FILE`）批量导入 dotenv 文件。发请求前先完整解析并校验输入（名称、重复、引号、4-65536 字节值、大小与 UTF-8），明文绝不出现在 stdout、stderr、错误、URL 或 JSON 汇总里；请求失败按密钥逐项报告 `complete`/`partial` 并返回非零。Secret 仍是仓库级作用域（没有环境密钥作用域，传 `--environment` 会被拒绝），Variable 的仓库/环境作用域与其保持分离。

`cache list --ref main`（别名 `--branch`）查询关联分支，标签用 `refs/tags/NAME`。先按 ref 和 `--created` 过滤，再应用 `--limit`。共享项仅列出，按 ref 删除只处理独占项。跳过来源未知的条目并在 stderr 提示数量。旧服务端无 v2 库存时拒绝按 ref 查询。原始 key 不可查询。`ci runs` 新增 `--user` 与 `--created`，与既有筛选一起在分页前由服务端执行；旧服务端缺少 `triggered_by_username` 时 `--user` 明确失败，`--created` 会本地过滤并提示。

`events wait`（三选一：`--pr N`、`--run ID`/`--pipeline ID`、`--release TAG`，可配 `--type` 与 `--timeout`）先取起始游标，再检查资源当前状态，然后长轮询订阅事件（默认 PR 合并/关闭、`pipeline.completed`、发布创建/发布/删除）。事件只触发复查，最终状态永远以资源当前状态为准，因此重复事件、游标过期（重新复查并重新锚定，结果 `cursor_expired: true`）与瞬时断连都安全。退出码：PR 已合并/运行成功/发布成功 0；未合并关闭、运行失败/取消、发布被删或超时 1；等待中权限被撤 4；资源不存在 8；Ctrl-C 130。`--json` 输出单个结构化结果（`resource`、`types`、`state`、`matched`、`timed_out`、`cancelled`、`already_terminal`、`cursor`、`cursor_expired`、`event`、`resource_state`、`elapsed_seconds`）。

仓库协作者权限为 `read`、`write` 或 `admin`；列表仅包含直接协作者，用户 ID 和协作者记录 ID 是不同的值。权限调整后会重新读取确认是否生效；旧版服务端可能存在更新未持久化的问题，CLI 会报错而不声称成功。

凭据助手按主机配置，只对 IronForge 生效，不会替换其他站点已有的 helper（如 osxkeychain）。

Windows 上 helper 必须写成 `.exe`（Git 不接受无扩展名的裸命令）：

```powershell
git config --global credential.https://your-forge.example.com/git.helper '!ifg.exe auth git-credential'
```

手册（man 页随归档一起发布，Homebrew 安装时自动放进 man1）：

```bash
man ifg            # 总览：全局开关、退出码、示例
man ifg-pr         # 单命令：ifg pr ..., ifg org ..., ifg ci ...
ifg help pr        # 同一份长描述，不装 man 也能看
```

命令补全：

```bash
ifg completions zsh  > ~/.zfunc/_ifg      # 或 bash / fish / powershell
ifg completions bash > /etc/bash_completion.d/ifg
```

代码搜索在未指定 `--ref` 时使用默认分支的全文索引。显式指定 `--ref` 时，逐行查找该 Git 树中的字面文本，忽略大小写，不改写索引。最多遍历 10,000 个条目，筛选后的文件总量上限为 32 MiB，超限会报错。两种模式均在分页前应用路径、文件名和语言筛选。

### 日常开发（开发版）

```sh
ifg auth login --host https://forge.example.com --web
ifg auth switch --user alice
ifg auth setup-git
ifg config set git_protocol https
ifg config list
ifg alias set mine 'pr list --author @me'
ifg mine --base main --draft=false --search fix
ifg repo set-default alice/demo
ifg repo sync
ifg browse --pr 42 --no-browser
ifg pr create --fill
ifg pr status
ifg pr view
ifg pr checks --watch --interval 5 --timeout 600 --fail-fast
ifg pr checks --required
ifg pr merge --squash --delete-branch
```

**登录与账号。** `--web` 需要支持设备授权的 IronForge 后端及网页，使用 HTTPS 或本机回环地址。无桌面环境可加 `--no-browser`。只在同一实例的网页中输入本人终端给出的 10 分钟验证码。确认后，客户端获得有效期 90 天的 `repo,user` 令牌，包括仓库写入和令牌管理权限。自动化任务仍建议使用受限 PAT 和 `--with-token`。同一实例可分别登录多个可识别用户名的账户，`auth status` 显示备用账户，`auth switch` 切换当前账户。退出仅移除当前账户的本地凭据，服务端撤销请使用「设置 → 访问令牌」。

**本地配置。** `auth setup-git` 默认在全局 Git 配置中仅为所选实例的 Git URL 前缀注册凭据助手，加 `--local` 可仅作用于当前仓库。`config get/set` 支持 `default_host`、`git_protocol`（影响克隆）和 `token_store`（影响后续登录）。别名展开为内置命令和按空白分隔的参数，保留附加参数，不能执行 Shell。使用纯环境变量凭据时跳过别名展开。`repo set-default` 只修改当前工作区的本地 Git 配置，可用 `--view` 查看或 `--unset` 清除，显式 `-R` 优先。`repo sync` 仅在干净的工作区将当前分支快进至远端同名分支，可用 `--source OWNER/NAME` 选择来源。`repo sync --fork` 不同：它请求服务端把 `-R` 指定的 Fork 分支从上游快进（`-b` 指定分支），不依赖本地检出，也不是镜像刷新。

**PR 工作流。** PR 选择器支持编号、同主机的完整 PR URL 或分支名；跨主机 URL 与 `-R` 目标矛盾会被拒绝，同名分支歧义报错，名为 `pr-N` 的分支没有检出标记时不会据此推断 PR。省略选择器时，使用 `pr checkout` 保存的仓库和 PR 关联（分支级，或 detached 检出的每工作树标记），或查找同仓库、同名来源分支唯一的开放 PR。`pr list` 支持 `--author`、`--base`、`--head`、`--draft[=false]`、重复 `--label`、标题与正文子串 `--search` 及 `--assignee`，筛选下推到服务端在分页前执行并在 `applied_filters` 中确认；旧服务端缺少确认时除指派外会在全部分页上本地过滤并提示，指派无法确认时明确报错。`--limit` 在筛选后截断。`pr status` 按仓库分页查询待审 PR。缺少该接口的服务端（包括 v0.6.0）仅提供工作台摘要。判断没有待审项之前，请先确认 `requested_reviews_complete` 为 `true`。`--fill` 使用本地提交补全未指定的标题和正文。`pr create` 支持 `--body-file FILE`（`-` 读标准输入）、可重复 `--reviewer`、`--label`、`--assignee`、`--milestone`（写入前按标题解析）和 `--dry-run`（服务端预览，不推送/发布分支也不创建 PR）；PR 创建成功但后续评审/标签/指派请求失败时，命令返回非零，并明确给出已创建 PR 编号、失败操作和恢复命令。`pr edit` 支持 `--milestone`/`--remove-milestone`（三态）、`--body-file`、`--base`、`--add-label`/`--remove-label`、`--add-assignee`/`--remove-assignee`，服务端未应用字段或缺少接口时报错。`pr comment --edit-last/--delete-last/--create-if-none` 只作用于普通 PR 评论，不触碰他人评论或行内审查线程。`pr timeline`/`pr commits` 分页合并并显示 fork 来源。`pr merge --auto` 与 `pr queue add` 可用 `--expected-head SHA` 绑定预期头提交，头提交变化时取消/失败并说明原因；`pr revert` 复用 commit revert 的预览、预期 SHA 与 mainline 规则，在新分支上回退并创建 PR，合并提交需 `--mainline`，多提交 rebase 合并需显式 `--commit`。`pr diff --name-only` 列出路径；`pr diff --patch` 输出可供 `git apply` 使用的统一补丁，二进制文件或截断/缺失补丁时报错且不输出半截补丁。`pr merge --disable-auto` 关闭自动合并且不执行合并；`pr queue list|add|remove` 操作合并队列。`pr merge --auto` 与 `pr queue add` 可加 `--expected-head SHA` 绑定预期头提交：服务端持久化约束并在真正执行前复核，头提交变化时取消自动合并或让队列条目失败并记录原因，不会自动改用新提交；写入前检查服务端是否支持绑定，旧端不支持时拒绝提交。若服务端声明支持却未回显绑定，命令会尝试撤销并报错。`pr timeline` 与 `pr commits` 按服务端分页合并输出并显示 fork 来源；`pr revert` 在新分支上复用 commit revert 的预览、预期 SHA 和 mainline 规则回退已合并 PR 并创建回退 PR，不直接写入受保护默认分支；合并提交未指定 `--mainline` 或 rebase 合并含多个提交未指定 `--commit` 时拒绝并说明所需输入。detached PR 检出时 `status` 报告 `(detached)`，`pr status` 的 `branch` 为 null。

**脚本兼容性。** `pr checks` 默认查询外部状态和同一 SHA 的最新内置流水线（需新服务端）。成功返回 0，失败或超时返回 1，待定返回 8。资源不存在也使用 8，可通过 `--json` 输出区分。旧脚本可加 `--report-only` 保留查询成功即返回 0 的行为。`--required` 使用服务端合并预检中的必选检查，`--watch` 每次重新读取 PR 头提交。`--delete-branch` 仅用于同仓库立即合并，不能与自动合并或幂等键合用。远端清理锁定合并时的 SHA，服务端拒绝清理时明确报告合并已成功。本地只尝试安全删除未变化的分支，保留无法安全切换或删除的分支。

**部署密钥与保护规则。** `repo deploy-key list|view|add|delete` 管理仓库级 SSH 部署公钥（仅仓库管理员；与账户 `ssh-key` 不同）。`add` 从 `FILE` 或 `-`（标准输入）读取恰好一个 OpenSSH 公钥，默认只读，只有显式 `--allow-write` 才允许推送；私钥、空输入、多条或混合公钥会被拒绝且错误不回显材料，重复公钥（包括已注册为账户 SSH Key 的公钥）由服务端返回 409。`delete` 按当前仓库内 ID 定位，需交互确认或 `--yes`。`ruleset list|view|check|create|edit|delete` 管理 IronForge 分支与标签保护规则，它不是 GitHub ruleset 模型：ID 仅在类型内唯一（`view`/`edit`/`delete` 必须带 `--kind branch|tag`），JSON 用 `kind`、`model` 和 `github_ruleset_equivalent: false` 明确区分。`ruleset check NAME [--kind branch|tag] [--action push|direct-commit]` 调用服务端只读预检，复用真实的推送/直接提交决策函数，并检查仓库写权限、归档状态与当前令牌的 scope/分支限制；输出 `allowed`、`denied` 或 `unknown`（未知绝不视为允许），并列出匹配规则、实际生效要求、适用对象、被拒原因和未知项。它不评估 PR 合并门槛，PR 请使用 `pr readiness`；分支检查的 `merge` 段只列出首个匹配规则的要求且保持 `unknown`。`create`/`edit`/`delete` 需要仓库管理员；`edit` 只发送显式指定的字段，未指定字段由服务端保留（标签规则编辑替换 `allowed_user_ids`，这是服务端标签 PATCH 唯一接受的字段；标签模式与分支名不可改名），`edit`/`delete` 需交互确认或 `--yes`；服务端没有版本前置条件，并发编辑为后写覆盖（JSON 中标记为 `concurrency`）。

**分支、标签、提交视图与仓库操作。** `branch create NAME [--from SOURCE]` 和 `tag create NAME [--from SOURCE]` 接受短分支/标签名（`main`、`v1`）、完整引用（`refs/heads/...`、`refs/tags/...`）或完整提交 SHA；同名分支与标签指向不同提交时明确报歧义。`branch rename OLD NEW [--expected-sha SHA] [--dry-run]` 与 `tag delete NAME [--expected-sha SHA] [--dry-run]` 先预览影响并把写入锁定到预览 SHA（引用已移动返回 409 `REF_ADVANCED`）；均需确认（`--yes`），`--no-input` 且无 `--yes` 会在发送任何请求前失败。`commit diff SHA [--parent N]` 返回有界文件 diff，`commit signature SHA` 返回签名状态；存在签名但无法取得验证信息时明确报告 `unknown`，不会视为已验证。`repo star`/`unstar`、`repo watch [--state watching|ignoring]`/`unwatch`、`repo stargazers` 与 `repo watchers` 管理星标和关注（幂等；关注者列表只含 `watching` 用户）。`repo transfer NEW_OWNER` 将仓库转移到本人账户或所属组织（遵守源仓库管理员/组织管理员规则），确认时显示完整目标 `NEW_OWNER/REPO`，并提示旧克隆及当前检出中匹配远端应执行的 `git remote set-url`。`repo fork --org ORG` 可 Fork 到组织，写入前检查服务端支持，避免误建个人 Fork。`repo edit --add-topic` / `--remove-topic` 与 `repo list --topic` 在保持仓库设置版本保护的前提下修改和筛选主题，筛选由服务端分页前完成并在 `applied_filters` 中确认。`repo mirror status|set|sync|delete` 与 `repo push-mirror status|set|sync|delete` 管理拉取/推送镜像；密码只能来自 `--password-file FILE|-`、`--password-stdin` 或隐藏提示，拒绝包含凭据的 URL，响应不会回显已存密码或密文。`repo autolink list|view|add|edit|delete` 管理仓库 autolink 规则：前缀为 1-50 个 ASCII 字母/数字/`-`/`_`，模板必须是包含 `{number}` 且不含凭据的绝对 `http(s)` URL，写操作支持 `--dry-run` 预览与确认（`--yes`），规则随仓库改名/转移保留。

**仓库合并策略。** `ifg repo edit --default-merge-method squash --allow-merge=false --delete-branch-on-merge` 设置默认合并方式、允许的方式和成功合并后的受保护清理。用 `--allow-merge=true`、`--allow-squash=true|false`、`--allow-rebase=true|false` 和 `--delete-branch-on-merge=false` 显式调整开关。`repo view --json` 显示策略与版本。未指定方式时，PR 就绪检查、即时合并、自动合并和队列使用仓库默认方式。保护分支、默认分支、Fork 分支、已前进分支和尚被其他开放 PR 使用的分支会保留，清理结果单独报告。

`pr merge --auto` 会区分已合并、等待中、已取消和已停用。立即完成合并时会显示提交及源分支清理结果。脚本可用 `--json` 读取 `.status` 和 `.merge.branch_cleanup`。

**仓库生命周期与模板。** `repo create --template OWNER/NAME` 复制服务端标记为模板的仓库（私有模板要求可读权限）；未用 `--default-branch` 覆盖时沿用模板的默认分支。`--readme KEY`、`--license KEY` 与可重复或逗号分隔的 `--gitignore KEY` 会自动启用 `--init` 并生成对应文件。在 `repo create` 上，含 `{{` 的 `--template` 值仍表示全局输出模板；也可使用 `--template-repo`。`repo template list` 列出可用模板，`repo template options [--kind gitignores|licenses|readmes|labels]` 列出键名，`repo template set --enable|--disable` 更新仅管理员可改的模板标记。`repo rename NEW` 读取 `settings_version`（或用 `--expected-version`）并在成功后打印旧克隆的 `git remote set-url origin` 提示；重名、版本过期或目标路径被占用返回 409 且不修改任何内容。`repo archive` / `repo unarchive` 仅管理员可执行，并需确认（非交互时加 `--yes`）。归档仓库仍可读（克隆/拉取、REST 读取、归档下载），但 Git HTTP/SSH 推送、REST 写入以及镜像同步、Fork 同步等后台写入在管理员解除归档前都会被拒绝。`repo sync --fork` 明确区分源（上游）和目标（Fork），只做快进；分叉历史、分支保护冲突与已归档 Fork 都会被拒绝且不覆盖 ref，也不会退化为镜像刷新。缺少这些路由的旧服务端会给出明确的不支持提示。

**仓库文件、模板与本地发布。** `repo read-dir [PATH] --ref REF` 返回路径、类型、大小与对象 SHA；`repo read-file PATH --ref REF` 默认输出解码后的原始字节（仅终端显示时清理终端控制字符；终端不直接输出二进制，需 `--output FILE`），在输出前校验声明大小、编码与截断标记；`--output` 目标已存在且未传 `--clobber` 时在发请求前失败，写失败不会破坏原文件或留下临时文件。`--ref` 支持带斜杠分支、标签、`refs/heads/...`/`refs/tags/...` 或完整提交 SHA；同名分支与标签并存且指向不同提交时未限定会明确报歧义。`repo gitignore|license list|view` 列出键名并查看模板内容。`repo list` 的 `--visibility public|private`、`--archived[=BOOL]`、`--fork[=BOOL]` 由服务端在分页前过滤并在 `applied_filters` 中确认，忽略未知参数的旧服务端会明确失败。`repo create --source PATH --push --remote NAME --clone` 发布已有本地检出：创建远端前先检查本地/远端冲突（空仓库或无提交、detached HEAD、已有同名 remote、已有目标目录、与 init/模板选项冲突）；只推送当前检出的单个分支，不暂存、不提交、不强推、不推送其他 refs；新 remote URL 不含令牌，未指定 `--remote` 时工作树、索引和原有 remote 均保持不变。创建后任一步骤失败都会保留已创建仓库，并输出已完成步骤、远端地址与不含凭据的恢复命令。`browse` 按 IronForge 实际网页路由与编码定位文件、目录（`--dir`）、提交（`--commit`）、ref（`--ref`）与行号范围（`--lines START[-END]`），`--no-browser` 仅打印 URL。


### 仓库和组织管理

```bash
ifg repo fork upstream/demo --remote fork         # 创建个人 fork，并在当前检出目录添加 Git remote
ifg repo fork upstream/demo --org acme            # Fork 到所属组织
ifg branch list -R yourname/demo
ifg branch create feature/x --from main -R yourname/demo
ifg branch rename old new --yes -R yourname/demo
ifg tag list -R yourname/demo
ifg tag create v1 --from refs/heads/main -R yourname/demo
ifg tag delete v1 --yes -R yourname/demo
ifg commit diff <SHA> --parent 1 -R yourname/demo
ifg commit signature <SHA> -R yourname/demo
ifg repo star -R yourname/demo
ifg repo watch -R yourname/demo
ifg repo stargazers -R yourname/demo
ifg repo transfer acme --yes -R yourname/demo
ifg repo edit --add-topic rust --remove-topic old -R yourname/demo
ifg repo mirror set --url https://upstream.example/repo.git --username reader --password-stdin < token.txt
ifg repo mirror sync -R yourname/demo
ifg repo push-mirror set --url https://target.example/repo.git -R yourname/demo
ifg repo autolink add TN 'https://tracker.example/{number}' --yes -R yourname/demo
ifg repo import start https://github.com/acme/demo --platform github --full --wait  # 完整迁移：包含 wiki、webhook、发布资源在内的全部元数据族
ifg repo import start https://github.com/acme/demo --platform github --issues --no-pull-requests --releases  # 单项开关覆盖预设
ifg repo import status 42
ifg repo import retry 42 --wait                   # 补导任意平台 partial 任务的失败项
ifg ssh-key add ~/.ssh/id_ed25519.pub --title laptop
ifg webhook create -R yourname/demo --url https://hooks.example.com/ironforge --event push
ifg org team list your-team
ifg org team set-repos your-team 3 --repo-id 17 --yes
```

导入支持 `--source-token-file FILE`，Webhook 写入支持 `--secret-file FILE`，两者都可以用 `-` 从标准输入读取。导入等待遇到 `partial`、`failed` 或超时时返回非零。`org team set-repos` 会替换整份团队仓库授权，使用 `--all-repos` 可授予组织内全部仓库的访问权限。

完整迁移：`--full`（别名 `--all`）打开全部元数据族（issue、PR、release、label、milestone、wiki、webhook、发布资源）；`--git-only` 关闭全部元数据族。单项开关（`--issues/--no-issues`、`--pull-requests/--no-pull-requests`、`--releases/--no-releases`、`--labels/--no-labels`、`--milestones/--no-milestones`、`--wiki/--no-wiki`、`--webhooks/--no-webhooks`、`--release-assets/--no-release-assets`）优先于预设；未使用预设且未指定的族不会出现在请求体中，由服务端默认值决定（webhook 默认关闭，发布资源默认开启）。`repo import status`、`wait`、`list` 的文本输出会打印 `stats` 中的已导入/跳过/失败计数；`--json` 仍返回服务端原始字段。`repo import retry` 支持任意平台的 `partial` 任务，只补导缺失项。

### 组合使用 P1 命令

用 `ifg pr list --fields number,title --jsonl` 逐行输出 PR。用 `ifg status --all --jq '.sections.requested_reviews.total'` 查询跨仓待审总数。组合使用 `--fields` 和 `--jq` 时，先投影再过滤。过滤器可能在写入成功后因返回数据而失败，重试前请先核对服务端状态。

分离 HEAD 的 PR 工作树会记录检出时的提交。手动切换到其他提交后，请明确传入 PR 编号。新增搜索条件需要服务端在 `applied_filters` 中确认生效。P1 服务端新增可空的工作流标识，历史流水线可能没有对应记录。

## 配置与凭据

用仓库受限 PAT 登录时，可以指定一个该令牌有权读取的仓库，也可以在同一实例的 Git 工作目录中登录。

```bash
ifg auth login --host https://forge.example.com -R owner/repo --with-token < pat.txt
```

如果 PAT 缺少 `user` scope，ifg 会先验证令牌对该仓库的 `repo:read` 权限，再保存凭据。`auth status` 和 `doctor` 会复查已记录的仓库。仓库命令仍通过 `-R` 或当前 Git 工作目录选择目标。

- 配置目录按优先级选择：`IRONFORGE_CONFIG_DIR`（非空时即为配置目录，`hosts.toml` 直接放在其中）> `$XDG_CONFIG_HOME/ironforge` > 平台默认（`$HOME/.config/ironforge`；Windows 为 `%APPDATA%\ironforge`）。空值视为未设置。配置文件为 `hosts.toml`（POSIX 的 0600 告警不适用于 Windows，权限由用户目录 ACL 控制）。写入是「临时文件 + 原子替换」，并对同目录的 `.hosts.toml.lock` 加排他锁，多个 `ifg auth` 并发执行不会互相覆盖
- 同一台机器上的多个 Agent 可以各用一个配置目录；每个目录的令牌只保存在它自己的 `hosts.toml` 中（0600），请求只携带所用目录的令牌：

  ```bash
  IRONFORGE_CONFIG_DIR="$HOME/.ifg-agent-a" ifg auth login --host https://forge.example.com --with-token
  IRONFORGE_CONFIG_DIR="$HOME/.ifg-agent-b" ifg auth login --host https://forge.example.com --with-token
  IRONFORGE_CONFIG_DIR="$HOME/.ifg-agent-a" ifg -R owner/repo issue list
  ```

- 设置 `IRONFORGE_CONFIG_DIR` 时 ifg 不读写系统钥匙串，即使 `hosts.toml` 写有 `token_store = "keyring"`：钥匙串按主机及账号区分，不同配置目录可能共用同一个条目。此时令牌保存在该目录的 `hosts.toml` 中，`auth login` 会提示这一点
- 仅环境变量凭据：同时设置 `IRONFORGE_URL` 与 `IRONFORGE_PAT` 时，命令不读取 `hosts.toml`、不探测钥匙串，也不创建配置目录或任何文件。适合无可写 HOME、无钥匙串的容器。此时 `--host` 须使用 URL 而不是配置中的名称；显式管理账户、配置和别名的命令仍会访问配置文件

  ```bash
  IRONFORGE_URL=https://forge.example.com IRONFORGE_PAT="$TOKEN" ifg api users/me
  ```

- `ifg auth status` 的 `source` 字段（表格的 SOURCE 列）给出凭据来源：`env`、`config-dir` 或 `default`；`config_dir` 给出读取配置文件的目录。令牌只以脱敏形式显示。`ifg doctor` 的 `config-dir` 检查项显示目录及是否可写；目录不可写只是告警，仅环境变量模式下也不影响凭据
- 钥匙串（可选）：`token_store = "keyring"` 时优先将 PAT 保存到系统钥匙串（macOS 钥匙串 / Linux `secret-tool` / Windows 凭据管理器）；写入不可用时会告警并回退到配置文件。主机条目中显式保存的文件 PAT 优先于旧钥匙串条目，直到一次成功登录将 PAT 写入钥匙串并清除文件副本；从钥匙串读出的 PAT 不会随配置更新写回文件。macOS 与 Windows 直接调用系统凭据 API，token 不会出现在进程参数里
- 配置凭据只会自动复用于相同协议、主机、有效端口和部署基础路径；覆盖为 HTTP 或另一部署路径时，不会自动携带原配置的 PAT。显式的 `IRONFORGE_PAT` 仍绑定到选定的目标。它覆盖配置时，`repo list` 会读取该令牌对应的用户名；缺少 `user` scope 时请显式指定 `repo list OWNER`
- `--json` 的 1.x 兼容规则、服务端字段边界和聚合输出见 [JSON 兼容契约](docs/json-compatibility.md)。输出会重新序列化，并非原始字节
- `-q/--template` 走轻量子集（`{{.field}}`、`{{.a.b}}`、`{{range .list}}…{{end}}`，列表自动逐项渲染）
- 管道输出自动关闭颜色与相对时间；`pr diff` 在终端里上色并走分页器
- Windows 终端：仅在 Windows Terminal / VS Code / mintty（`WT_SESSION`、`TERM_PROGRAM`、`TERM`）下启用颜色，传统 `cmd.exe` 等价 `--no-color`；分页器默认直出，可设 `PAGER` 覆盖

## 非交互使用（脚本与 AI Agent）

传入 `--no-input`，或设置 `IFG_NO_INPUT=1`（取值 `1` 或 `true`；命令行参数优先于环境变量），ifg 就不会等待人工输入。凡是需要人回答的地方，都会立即以用法错误退出（退出码 2），并在错误信息里指出应改用的参数：

- 破坏性命令（`repo delete`、`ci artifact delete`、`secret delete`、`variable delete`、`cache delete`、`repo rename`、`repo archive`、`repo unarchive`、`repo collaborators remove`、`repo deploy-key delete`、`ruleset edit`、`ruleset delete`、`wiki delete`、`release delete`、`release delete-asset`、`issue transfer`、`label delete`、`milestone delete`、`branch delete`、`board delete`、`board column delete`、`board card delete`、`project delete`、`project column delete`、`project card delete`；`branch delete` 加 `--dry-run` 时不删除，也无需 `--yes`）没有 `--yes` 时拒绝执行，不做任何变更。
- `auth login` 不再读取无回显提示或隐式的 stdin；请使用 `auth login --with-token` 并通过管道传入 PAT。
- `issue create --editor` 与 `pr create --editor` 不再启动 `$EDITOR`；请改用 `-t`/`-b`（以及 `issue create` 的 `--body-file`）。
- 分页器不启动，输出直接打印。
- ifg 启动的 git 子进程会设置 `GIT_TERMINAL_PROMPT=0`、清空 `GIT_ASKPASS`；若用户未设置 `GIT_SSH` 或 `GIT_SSH_COMMAND`，则使用 `ssh -o BatchMode=yes`。凭据缺失时 `git` 直接失败，不会挂起。注意：此时 `GIT_SSH_COMMAND` 会覆盖 git 配置里的 `core.sshCommand`，需要自定义 ssh 选项时请改用 `GIT_SSH_COMMAND` 环境变量。
- 显式的 `--file -`、`--input -` 与 `auth login --with-token` 仍然读取 stdin。操作系统钥匙串自身弹出的解锁提示不受此开关控制。

**`--no-input` 不等于 `--yes`**。它从不替调用方确认：破坏性命令仍需显式传入 `--yes` 才会执行，例如 `ifg --no-input repo delete OWNER/NAME --yes`。

## 幂等写入（超时后安全重跑）

写命令超时后，调用方不知道服务端是否已经执行。给命令加上 `--idempotency-key <KEY>`（或设置 `IRONFORGE_IDEMPOTENCY_KEY`，命令行参数优先），ifg 会把它作为 `Idempotency-Key` 请求头发送。同一个键重跑同一请求时，服务端返回第一次的结果，不会重复创建。

- 键由调用方自己选择，ifg 从不生成。取值为 1 到 255 个字符，只能是 `A-Z`、`a-z`、`0-9`、`.`、`_`、`:`、`-`；格式错误直接以退出码 2 失败，且不发送任何请求。
- 只有“一次调用只发一个写请求、且路由受服务端支持”的命令接受该参数，例如 `issue create/comment/close/reopen`（带 `--attach` 时除外）、`issue edit`（仅单个编号，含关系快捷参数）、`issue attachment upload`、`pr attachment upload`、`issue pin/unpin/lock/unlock/develop`、`pr create/edit/close/reopen/comment/review/merge/update-branch/reviewers add|remove`、`commit create/apply-patch/cherry-pick/revert`、`branch delete`、`label`、`milestone`、`wiki` 的增改删，`release edit/delete/delete-asset` 与 `repo create`。`ifg schema` 中的 `accepts_idempotency_key` 列出了全部命令。
- 其他命令（包括所有读命令、`release create`、`release upload`、`issue transfer`、`repo edit`、`ci`、`collab` 等）收到该参数时以退出码 2 拒绝，不发送任何请求。`release create` 会对每个附件各发一次请求，共用同一个键会被服务端以 `IDEMPOTENCY_KEY_REUSED` 拒绝。
- 带键的写请求在连接中断、HTTP 5xx 和 429 时会用同一个键自动重试（沿用退出前的退避与重试次数设置，并遵守 `Retry-After`）。不带键的写请求从不自动重试。
- 服务端拒绝时，错误对象的 `reason` 原样输出（例如 `IDEMPOTENCY_NOT_SUPPORTED`、`IDEMPOTENCY_KEY_REUSED`，后者为 409）。

```sh
ifg --idempotency-key "release-notes-v1" -R alice/demo issue comment 12 -b "shipped"
IRONFORGE_IDEMPOTENCY_KEY="retry-42" ifg -R alice/demo pr merge 7 --squash
```

## 工作流与流水线运行

**工作流**是仓库里声明的一个文件；**流水线**是它的一次运行。两者是不同命令，因为它们回答不同的问题，混淆它们最容易让人误以为 CI 坏了：

| 问题 | 命令 |
|---|---|
| 这个仓库声明了什么，开着吗？ | `ifg workflow list` |
| 跑过什么？ | `ifg ci runs` |

工作流从没跑过的仓库仍然有工作流；文件后来被删掉的运行仍然是运行。

支持的是 IronForge 实际执行的两种格式：

| 文件 | 格式 | 可手动运行 |
|---|---|---|
| `.gitea/workflows/*.yml`（或 `.yaml`） | Gitea Actions，兼容 GitHub | 可以，需 `on: workflow_dispatch` |
| `.ironforge-ci.yml` | 原生 `script` 格式 | 不可以；`when: manual` 的作业是**作业**闸门，不是工作流触发器 |

- 稳定标识是**仓库相对路径**（`.gitea/workflows/ci.yml`）：它唯一，且不随显示名改名而变化。`list` 与 `view` 同时显示显示名、来源格式、声明的触发器与启停状态。两个文件共用一个显示名时会被拒绝，并列出可选的标识——请传路径。
- `--ref` 从另一个提交读取定义；不带时用默认分支。无法成为流水线的文件仍会被列出并给出原因（表格里是 `invalid`，`view` 里是具体信息），而不是悄悄消失。
- `workflow view --yaml` 按列表响应的同一个提交读取源文件字节（ref 只解析一次，分支前移不会换文件）；路径逐段编码，重名拒绝，二进制/非文本直接报错不输出，终端上会清理控制字符；不能与结构化输出参数同用。
- `workflow run` 只接受声明了 `workflow_dispatch` 的工作流。值通过 `--input NAME=VALUE` 传入，并先按声明校验：工作流没声明的输入、不是 `true`/`false` 的 `boolean`、不在 `options` 里的 `choice`、或缺少必填输入，都会以退出码 2 失败且不发送任何请求。值以 `INPUT_<NAME>` 环境变量交给作业——绝不拼接进 shell 文本，所以 `$(rm -rf /)` 这样的值只是数据。
- `--json` 只影响输出。用 `--inputs-json FILE` 读取 JSON 对象，或用 `--inputs-json -` 读取标准输入。字符串、布尔值和数字按文本发送。也可重复传 `--input`（`-f`、`--raw-field`）指定字面量，或用 `--field`（`-F`）指定字面量、`NAME=@FILE`、`NAME=@-`。同名输入、混用 JSON 与字段参数、未声明的管道输入均会在调度前被拒绝。自动化脚本不传输入时请关闭闲置管道。
- `run` 打印流水线编号，`ifg ci view`、`ifg ci logs`、`ifg ci wait` 原样接受；`--wait` 会像 `ci run --wait` 一样跟到终态。
- `workflow disable` 改变推送是否跑 CI，所以会要求确认；`--yes` 用于非交互确认，`--no-input` 且没有 `--yes` 时直接拒绝而不是当作同意。`workflow enable` 反之。两者都带上读到的版本号，并发改动会被拒绝（409）而不是覆盖；`--if-changed` 把「已经是该状态」变成空操作而不是报错。
- 启停状态按仓库持久化，跨推送保留。停用的工作流不会在推送、拉取请求或手动运行时执行。
- 这些路由需要较新的服务端。旧服务端返回 404，ifg 会提示「服务端早于 `ifg workflow`」，而不是说工作流不存在。

```sh
ifg workflow list --enabled true --limit 10
ifg workflow list --all                                 # 包含已禁用的工作流
ifg workflow view .gitea/workflows/release.yml --web
ifg workflow view .gitea/workflows/release.yml
ifg workflow run release --ref refs/heads/main --input target=staging --input dry_run=true
echo '{"target":"staging","dry_run":true}' | ifg workflow run release --inputs-json - --json
ifg workflow run release --input target=staging --wait --timeout 600   # 之后像普通流水线一样跟进
ifg workflow disable release            # 会先询问；脚本里用 --yes
ifg workflow enable release
```

### 管理已有流水线

```bash
ifg run list -L 5
ifg run view 42 --verbose
ifg run watch 42 --interval 3 --exit-status
ifg run rerun 42 --failed
ifg run download 42 -n report.txt -D ./reports
```

整条重跑会产生新的流水线 ID，单作业重跑保留原 ID 并增加尝试次数。`run watch` 默认每 3 秒查询一次。指定 `--exit-status` 后，失败或取消返回非零。人工门禁、请求错误和超时始终返回非零。`ci watch` 保持原有退出行为。

如果曾经定义 `run` 别名，旧用法在无歧义时仍可用。与内置子命令重名时，ifg 会在请求前拒绝执行。可先用 `ifg alias list` 查看原定义，用 `ifg alias set` 复制到新名称，再运行 `ifg alias delete run`。

## 扩展

`ifg extension` 安装并运行你自己信任的 `ifg-<name>` 程序，模型对齐 `gh extension`：一个扩展就是一个可执行文件，接收你给的参数并返回自己的退出码。ifg 不校验、不签名、也不背书任何扩展——安装即是你做出的信任决定。安装时不会运行任何东西，也不会执行安装钩子。

```bash
ifg extension create hello              # 生成 ./ifg-hello（不安装）
ifg extension install ./ifg-hello       # 复制本地程序
ifg hello one two                       # 简写
ifg extension exec hello -- one two     # 同一个程序，始终可达
ifg extension list                      # 脚本里加 --json
ifg extension install OWNER/ifg-hello   # 从 IronForge Release 安装
ifg extension upgrade hello             # 升级到最新 Release（--tag 固定版本）
ifg extension upgrade --all --dry-run   # 只报告不安装
ifg extension remove hello              # 会先询问；脚本里用 --yes
```

**存放位置。** `<配置目录>/extensions/<名称>/` 下是 `extension.toml`（`name`、`version`、`executable`、`source`，远端安装还有 `origin` 与 `tag`）和程序本身。ifg 只在这个目录里查找：`PATH` 上或当前目录里的同名程序永远不会被发现。两个配置目录（`IRONFORGE_CONFIG_DIR`）互不可见。

**解析顺序。** `ifg 名称 参数…` 依次尝试：内置命令、用户别名、已安装扩展。内置命令名永远不能被装成扩展；同名别名会盖住扩展，此时 `ifg extension exec 名称` 始终能直达程序。拼错的名字仍然是用法错误（退出码 2），绝不会去执行别的东西。

**如何运行。** 直接 spawn，不经过 shell，每个参数都是独立的值：空格、中文、前导短横线和 shell 元字符原样到达，不会被再次解释引号。标准输入输出与错误都继承，所以流式输出和交互提问照常工作；退出码成为 ifg 的退出码，扩展返回 7 时 `ifg` 也返回 7。ifg 不在程序前后打印自己的任何内容。

**信任边界。** 扩展是以你本机权限运行的第三方程序。ifg 不注入令牌、不注入任何 `IRONFORGE_*` 变量，也不注入协作会话密钥，所以它拿不到比你启动的任何进程更多的服务端权限；需要调用 API 的程序自己去执行 `ifg`。你 shell 环境里本来就有的东西它照样能看见。名称之前的全局参数（`-R`、`--host`、`--json` 等）属于 ifg，不会转发；名称之后的一切都属于程序，包括后面出现的 `--json`。

**本地与远端。** 本地安装只复制选中的文件或显式指定的包目录并记录 `source = local`，没有 Release 可取，`extension upgrade` 会说明原因后停下。远端安装读取 IronForge Release，为本机挑出唯一匹配的资产，校验服务端记录的 SHA-256，并记下 `origin` 与 `tag`，因此之后可以升级。

**远端资产命名。** 必须恰好匹配一个资产：`ifg-<名称>-<target>`（也接受 `-<版本>-<target>`，以及同名的 `.tar.gz`），`<target>` 是 Rust 目标三元组，例如 `aarch64-apple-darwin` 或 `x86_64-pc-windows-msvc`。三元组按完整匹配，绝不做子串匹配。没有匹配资产返回退出码 8；匹配到两个则报错而不是猜一个；没有记录摘要、或摘要对不上的资产一律拒绝。任何失败都不会影响已安装版本。

**原子升级。** 安装先落到 `extensions/.staging-*`，在锁文件保护下用 rename 移入正式位置，所以下载中断、校验失败或并发升级都不会留下装了一半的版本或残留临时目录。`.staging-*` 与 `.backup-*` 既不会被列出，也不会被发现。

**坏目录可见但不会被执行。** 元数据解析失败、`executable` 不是目录内的纯文件名、程序是符号链接、或缺少执行位，都会在 `extension list` 里带着 `error` 原因列出，并以退出码 1 拒绝执行——既不会运行，也不会悄悄从列表里消失。

**平台规则。** Windows 上 `extension create hello` 生成 Rust 源码，安装前执行 `rustc ifg-hello/main.rs -o ifg-hello/ifg-hello.exe`。预编译扩展无需安装 Rust。Windows 上程序必须是 `.exe`；`.cmd`/`.bat` 无法原样传递参数，安装时即拒绝。Unix 上程序必须有执行位。`schema`、`--help` 和补全都不会执行扩展。

**发现。** `ifg extension search [QUERY]` 结合仓库搜索、候选仓库主题与最新 Release，明确标注与本机兼容是已确认（`compatible`）还是仅候选（`candidate`）。只有同时满足以下条件才确认兼容：仓库名为合法的 `ifg-<名称>`、最新 Release 已发布（非草稿）、恰好有一个匹配本机目标的资产、且该资产记录了 SHA-256 摘要。仅有主题（`ifg-extension` 或 `ifg`）、缺少 Release 或匹配资产、资产歧义、缺少摘要都会列为候选并给出原因与未通过的 `checks`。支持 `--owner`、`-R OWNER/REPO`（只检查单个仓库）、`--page`、`--limit`（默认 30，最大 100）以及结构化输出。发现只读，绝不隐式安装或运行任何程序。`ifg extension browse [QUERY]` 打开 Web 搜索页（`-R` 打开仓库 releases 页），`--no-browser` 只打印 URL，`--json` 返回 `{url, opened}`。

## Skill 管理

`ifg skill` 通过 IronForge Skill 注册表搜索、预览、安装、更新、移除和发布技能内容包。Skill 是内容包（`SKILL.md` 及附属文件），始终作为数据对待：ifg 不会执行 Skill、不会运行安装脚本，也不会把仓库说明、清单、预览文本或归档内容当成指令。Skill 安装在独立受控根目录（`<配置目录>/skills` 或 `--dir DIR`），与扩展可执行程序保持独立边界，绝不写入 Codex、Claude 或其他 Agent 的全局技能目录。

```bash
ifg skill search pdf --owner alice              # 注册表发现；也可用 -R owner/repo 过滤
ifg skill list                                  # 本地已安装；--registry -R owner/repo 列出注册表条目
ifg skill preview alice/skills pdf-tools@1.0.0  # 版本清单、来源仓库与 SKILL.md（作为数据展示）
ifg skill install alice/skills pdf-tools --constraint '^1.2' --dir ./skills-root
ifg skill update --all --dry-run                # 只报告，不下载也不写入
ifg skill update pdf-tools --version 1.0.0      # 切到精确版本（可用于回滚）
ifg skill remove pdf-tools --yes                # 默认询问；只删除本工具登记的目标
ifg skill publish -R alice/skills --path skills/pdf --ref main --version 1.0.0
```

**安装边界与校验。** `install` 按版本约束解析到精确、未撤回版本，校验来源（`source_verified`，由服务端从提交构建）、清单、提交、`x-checksum-sha256`/`x-content-digest` 响应头与解压内容摘要，并将归档文件列表与清单逐字节比对。缺失摘要、越界路径、链接、特殊设备文件、重复或大小写冲突条目、清单外文件以及超限解压结果都会在写入前被拒绝。文件先在隔离暂存目录落盘，再在锁内原子切换；安装或更新失败保留旧版本。已存在但未由 ifg 安装的同名目录永远不会被覆盖或删除。

**更新、移除与发布。** `update` 从安装时记录的来源仓库重新解析版本；`--dry-run` 只解析；多个 Skill 时逐项报告，任一项失败命令返回非零且失败项保留旧版本。`remove` 只操作 ifg 登记表内的目录，未带 `--yes` 时会先确认。`publish` 调用 IronForge 从 Git ref 与路径的树构建 Skill 的接口并记录提交：相同版本相同内容重复请求是成功空操作（`existing: true`），同版本不同内容返回 `VERSION_IMMUTABLE`（409），无写权限返回 403。与 `gh skill publish` 不同，它不上传工作目录，也不创建 Release 或标签。`skill search` 通过 `GET /skills` 的 `owner`/`repo` 参数过滤；旧服务端忽略参数时会在 stderr 明确告警并在本地过滤，不会把未过滤结果冒充过滤结果。受限 PAT 不能使用跨仓库发现（403），可改用 `skill list --registry -R OWNER/REPO`。
## 服务端提交与合并预检

`commit` 和 `pr update-branch` 让服务端直接写提交，不需要本地检出。当前基线已包含这些接口，旧服务端可能返回 404。

- 每个写命令都必须带 `--expected-sha`（`pr update-branch` 为 `--expected-head`）：调用方读到的完整 40 位 SHA，不接受缩写。分支已移动时服务端返回 409 `REF_ADVANCED` 且不写入，ifg 不自动重试；重新读取后再用新的 SHA 重试。服务端从不替你创建分支。
- `--dry-run` 让服务端做完全部检查并返回预览，不写入；预览对象的形状不同于真实结果，`not_evaluated` 列出没有评估的副作用（webhook、CI、通知）。
- `commit create --files` 接受 JSON 数组（`-` 读 stdin）：`{"operation":"create","path":…,"content":…}`、`{"operation":"update","path":…,"content":…,"sha":<读到的 blob>}`、`{"operation":"delete","path":…,"sha":…}`、`{"operation":"move","from":…,"to":…,"sha":…}`。要么全部落进一个提交，要么分支不动。
- `commit apply-patch` 接受 `git diff` 形状的统一 diff（至多 1 MiB、500 个路径）；补丁里含密钥时服务端返回 422。
- 通过 agent 令牌写入的提交以该 agent 署名（`<用户名>@agents.invalid`）。
- `pr readiness` 与合并走同一套规则，所以预检结论和 `pr merge` 此刻的行为一致。它只回答“现在能不能合并”；合并队列位置、CODEOWNERS 请求和自动合并的效果不在评估范围内（`not_evaluated`）。

## Agent 账号与草稿分支

当前基线已支持这些命令，旧服务端可能返回 404。

- `ifg agent …` 管理你名下的 agent 账号（`list`、`create`、`view`、`edit`、`token list|create|revoke`）。必须用你本人的登录：agent 自己的令牌管不了 agent，另一人的 agent 与不存在的 agent 一样返回 404。停用（`edit --deactivate`）后其令牌立刻失效，`--activate` 可恢复；服务端没有删除 agent 的接口。
- `agent token create` 的令牌只有创建时可见：ifg 把它写入 `--token-file`（新建、仅属主可访问：Unix `0600` / Windows 受保护 DACL，已存在的文件绝不覆盖），不会打印到终端或日志，`--json` 里也没有 `token` 字段而是 `token_file`。令牌只能带仓库类 scope，默认 `repo:write`；`--allow-repo` 限定仓库，`--allow-ref` 进一步限定可写分支（需要 `--allow-repo`）。服务端拒绝请求时不会留下空文件。令牌已创建但写文件失败时，错误信息给出撤销命令。
- `ifg draft …` 管理仓库的草稿命名空间：`create PREFIX --ttl 2h`（前缀形如 `agent/<id>/`，段必须是你自己或你名下 agent；时长 1 分钟到 30 天，支持 `90s`、`30m`、`12h`、`7d`）、`extend ID --by 1d`（只能延长，上限为创建时 TTL 的 4 倍）、`close ID`（立即停止接收推送，宽限期后删除分支，需确认）、`list`。
- `notifications prefs set` 默认改全局设置；只有显式传 `-R OWNER/NAME` 才作用于该仓库（不会从 git remote 推断，避免全局改动变成仓库级）。事件名先对照服务端目录检查，拼错会列出可用的名字而不是悄悄存一条无效设置。
- 这些写命令不支持 `--idempotency-key`（服务端没把对应路由列为支持幂等键）。`agent token revoke` 与 `draft close` 登记为破坏性命令，需 `--yes` 或交互确认。

## 多 Agent 协作

固定基线的本地镜像 ID 和 OpenAPI 快照包含协作接口；不同部署应先确认其服务端具备这些接口。用户 PAT 用于身份和仓库权限；每个 Agent 还需要独立的会话凭据。会话名称和消息正文均是自报内容，不是安全身份或可信指令。

```bash
# 每个 Agent 使用各自的新文件；文件不会覆盖已有文件
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" session start --name 'Agent A' --client codex
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-b.json" session start --name 'Agent B' --client codex
ifg -R owner/repo collab session list
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" task create --title '实现功能' --owner-session '<A 的会话 ID>'
ifg -R owner/repo collab task list
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" message send '<任务 ID>' --key message-1 --body '已完成初步实现' --target-session '<B 的会话 ID>'
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" handoff create '<任务 ID>' --key handoff-1 --to '<B 的会话 ID>' --summary '请继续验证'
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-b.json" inbox
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-b.json" handoff accept '<交接 ID>' --expected-version '<交接版本>'
# Agent 发起问题；不带 --session-file 时以用户身份操作
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-b.json" question ask '<任务 ID>' --key q-1 --title '选择方案' --body '请选择' --option 方案一 --option 方案二
ifg -R owner/repo collab inbox --user
ifg -R owner/repo collab question view '<问题 ID>'
ifg -R owner/repo collab question answer '<问题 ID>' --key a-1 --expected-version '<版本>' --context-hash '<已查看的 context_hash>' --option-id o1
ifg -R owner/repo collab task reassign '<任务 ID>' --key move-1 --expected-version '<任务版本>' --expected-owner '<原会话 ID>' --to '<新会话 ID>' --reason '用户重新分配'
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" work-package create '<任务 ID>' --key wp-1 --goal '实现解析器' --commit '<完整提交 SHA>' --completed '解析器' --next-step '补充测试'
ifg -R owner/repo collab work-package list '<任务 ID>'
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" dependency add '<任务 ID>' '<前置任务 ID>' --key dep-1 --expected-graph-version '<dependency list 返回的 graph_version>'
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" decision create '<任务 ID>' --key dec-1 --title '采用方案一' --rationale '与问题答复一致'
ifg -R owner/repo collab condition list '<任务 ID>'
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" condition set '<任务 ID>' --file conditions.json   # 文件须含 client_request_id、expected_version、conditions；--file - 读取 stdin
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" condition confirm '<任务 ID>' '<条件 ID>' --key confirm-1 --note '已人工确认'
ifg -R owner/repo collab task status '<任务 ID>'
ifg -R owner/repo collab budget view '<任务 ID>'
ifg -R owner/repo collab --session-file "$HOME/.ifg-agent-a.json" usage report '<任务 ID>' --key usage-1 --unit tokens --source ci --amount 1200 --period-start 2026-11-01T00:00:00Z --period-end 2026-11-02T00:00:00Z
ifg -R owner/repo collab usage list '<任务 ID>' --unit tokens
ifg -R owner/repo collab rules --ref main --path src
ifg -R owner/repo collab overview --sections awaiting_me,in_progress --limit 10
```

会话文件含仅展示一次的密钥，绑定服务端 URL 和仓库，Unix 创建权限为 `0600`，Windows 以受保护 DACL 仅授予属主（等价 `0600`）；不要提交或分享，保留该文件可在新进程中恢复会话。加载时复核文件仅属主可访问，被放宽或调包的文件会被拒绝。任务更新和交接接受/取消需传入最新 `--expected-version`；消息与交接的 `--key` 由调用方生成并在重试同一请求时复用，不同请求不能复用。任务、会话和交接列表返回 `next_cursor`；消息列表使用 `next_after_seq` 和 `--after-seq` 翻页。协作命令默认输出 JSON。会话和任务操作也支持 `--template`。

`question view` 返回上下文及 `context_freshness`；回答时应先检查上下文，再明确传入读取到的版本和哈希，服务端会拒绝过期上下文。只有任务无人负责或原会话已结束、已过期时才可申请 `task claim`。短时离线仍需协调。接受交接只表示收到，负责人不变。用户可直接用 `task reassign` 改派，不携带会话文件。两种接管操作均需当前任务版本和幂等键，省略 `--expected-owner` 表示预期无人负责。问答与接管列表用 `next_cursor` 翻页。定向消息请查任务的 `message list`，收件箱不逐条列出消息。

`condition set` 原样发送 `--file` 指定的 JSON 对象，因此文件须自带 `client_request_id`、`expected_version`（最近读取的版本，0 表示尚未定义）和 `conditions`；非对象或无效 JSON 返回用法错误且不发送请求。`condition confirm`、`usage report` 的 `--key` 为幂等键。预算和用量仅作参考，服务端不据此强制执行任何限制。

### 只读批次交接

用 `ifg collab resume --batch ./round-17 --summary` 恢复交接现场，用 `ifg collab verify --batch ./round-17 --stage combine --no-input` 判断能否开始组合验收。普通 Git 批次无需登录 IronForge。已知协调组或任务可用 `resume --group ID` 或 `resume --task ID` 查看可见上下文。清单示例、离线行为和退出码见 [批次交接指南](docs/collab-batch.md#中文说明)。

换终端后，用 `ifg collab batch list --root ./handoffs` 查本机批次，或用 `ifg -R OWNER/REPO collab group list` 在锚仓[查找协调组](docs/collab-discovery.md)。进入任务所属仓库后可[查询任务上下文和声明路径重叠](docs/collab-context.md)。判断能否集成仍需核对清单和交付证据。

三组并行开发时，主控用 `ifg collab batch init` 和 `prepare` [准备批次和独立工作树](docs/collab-prepare.md)。各组[按改动选测并提交证据](docs/collab-checks.md)。主控逐项认可后，用 `ifg collab verify --batch DIR` 核对交付，再用 [`ifg collab batch preflight --batch DIR --strict`](docs/collab-preflight.md) 在临时目录中预检组合顺序。

需要平台协作时，可[按固定模板向 IronForge 派工](docs/collab-dispatch.md)。主控可[盘点构建目录并采集验证记录](docs/collab-resources.md)，换终端后用 `ifg collab batch integration --batch DIR --offline --summary` [恢复集成进度](docs/collab-integration.md)。纯 Git 批次无需配置 IronForge。

## 文档

- [ifg 项目设计](docs/architecture/ifg-project-design-2026-11.md)：结构、关键决策、内部设计、测试、发布与里程碑
- [客户端 CLI 设计草案](docs/architecture/client-cli-design-2026-11.md)：命令设计、配置格式、输出约定、服务端缺口
- [发布验收清单](docs/release-checklist.md)：GitHub CI、服务端兼容性、候选打包与发布验收
- [Windows 验证清单](docs/windows-verification.md)：逐项可执行的实机验证（凭据后端、`--web`、路径编码、并发写、发布产物）

## 许可证

[MIT](LICENSE)，与 IronForge 一致。

## 平台支持

| 平台 | 状态 |
|---|---|
| macOS（arm64 / x86_64） | 已发布 |
| Linux（musl，arm64 / x86_64） | 已发布 |
| Windows（x86_64-msvc） | 已发布 ZIP 包 |

主分支推送和 PR 的日常 CI 暂时只跑 Linux。独立的发布流程仍为三个平台打包。

平台实现和历史发布状态不代表每个新候选提交都已在所有平台验收；本轮 Unreleased 的具体提交、CI、原生凭据及产物证据见 [发布验收记录](docs/release-checklist.md)。

Windows 已知限制：颜色仅在 Windows Terminal / VS Code / mintty 下启用；默认不启分页器（可用 `PAGER` 覆盖）；未签名 exe 可能触发杀软告警。带参数编辑器配置支持解析 Windows 路径，但尚需在 Windows 上实测。

## 开发

```bash
scripts/check.sh --storage                         # 并行开发前后由主控用 cargoy 只读盘点构建目录
scripts/check.sh -p ifg --test search_subcommands  # 只测搜索命令
scripts/check.sh -p ifg-client --test contract      # 只测客户端契约
scripts/check.sh --full                            # 集成时统一执行，等价于 CI 的无参数调用
```

Windows（PowerShell，无需 Git Bash）：

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/check.ps1
```

```bash
bash scripts/e2e-docker.sh  # 用固定的本地镜像启动隔离实例，运行真实端到端测试
# 使用明确支持 fork PR 镜像的较新镜像，单独验证源分支和 fork 删除后的恢复：
IFG_E2E_IMAGE=<本地兼容镜像> bash scripts/e2e-docker.sh --fork-mirror
scripts/e2e.sh      # 端到端：需要可达的 IronForge 实例（默认 localhost:8080）
                    # 可选 CI 使用 Linux 自托管 runner，配置见 docs/ci-e2e-runner.md
scripts/release.sh  # 发布产物：四架构 tar.gz + Windows zip + SHA256SUMS（Windows 部分需在 Windows 上运行 `--windows`）
scripts/bump-tap.sh <version> <formula>  # 发版后同步 Homebrew formula（读 SHA256SUMS）
scripts/bump-scoop.sh <version> <manifest>  # 发版后同步 Scoop manifest（读 SHA256SUMS）
scripts/gen-man.sh                       # 重新生成 man/（check.sh 会校验是否最新）
```

工具链版本固定在 `rust-toolchain.toml`（若设置了 `RUSTUP_TOOLCHAIN` 环境变量，它会覆盖该文件）。
