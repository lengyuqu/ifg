# PR 评审与 Git 操作

## 评审人与创建内容

`ifg pr edit 42 --add-reviewer alice --remove-reviewer bob` 对指定的评审请求做增量更新。两个选项都可重复，用户名去重后冲突的请求会在写入前被拒绝。每次变更后回读评审请求，`--json` 输出的 PR 对象包含 `requested_reviewers`。如果中途失败，stderr 会列出已确认的步骤。可以用 `ifg pr reviewers list 42` 核对当前状态，再重试剩余选项。评审人编辑可能触发多个写请求，沿用 `pr edit` 的多步骤写入规则。

`ifg pr create --reviewer alice,my-org/backend` 和 `ifg pr edit 42 --add-reviewer my-org/backend` 支持把个人与组织团队混合使用。也可以用 `ifg pr reviewers add 42 my-org/backend` 或 `ifg pr reviewers remove 42 my-org/backend` 单独修改一项。团队名称按照当前组织和团队名称显示，PR 编号和现有个人条目格式沿用旧版本。

`ifg pr reviewers list 42 --json` 的团队条目包含 `team_id`、`organization`、`team`、`handle` 和 `eligible_member_count`。团队成员按实时组织成员关系和仓库可读权限计算。评审者的仓库权限和批准资格来自现有授权，团队请求只记录分派。老服务端继续返回个人评审请求，团队写入在发现仓库 API 缺少 `supports_pr_team_reviewers` 时提前退出。

三种创建时的提交填充模式互斥。它们按从祖先到后继的顺序读取 `base..head` 中的非合并提交，优先使用对应仓库已获取的远端跟踪引用。fork PR 的 `--head OWNER:BRANCH` 需要先获取指向该 fork 的远端跟踪引用。缺少共同历史或提交范围为空时，需要补全历史或同时显式提供标题和正文。

| 模式 | 缺省标题 | 缺省正文 |
| --- | --- | --- |
| `--fill` | 最早提交的主题 | 单个提交用其正文，多个提交用主题列表 |
| `--fill-first` | 最早提交的主题 | 最早提交的正文 |
| `--fill-verbose` | 最早提交的主题 | 单个提交用其正文，多个提交用完整提交消息 |

显式的 `--title` 和 `--body` 或 `--body-file` 分别覆盖填充的对应字段。经 `--editor` 确认的内容最终提交。

## 差异与检出

`ifg pr diff 42 --exclude 'docs/**' --exclude '*.bin'` 从普通差异、`--name-only` 和 `--patch` 输出排除相同的文件。glob 区分大小写，按仓库相对路径匹配。普通通配符不跨目录分隔符，`**` 可跨目录。重命名任一侧匹配即排除整个变更。已知全局截断、无法识别所有路径，或者保留的二进制摘要或不完整内容无法生成可应用补丁时，命令返回错误。

`ifg pr checkout 42 --worktree ../review --recurse-submodules` 在目标工作树中递归初始化子模块并检出记录的提交。Git 会按用户配置处理访问权限和协议。如果递归步骤失败，命令返回错误并保留已完成的 PR 检出。处理 Git 报告的问题后可再次执行原命令。

## 合并提交与源分支更新

`ifg pr merge 42 --squash --subject '合并标题' --body-file message.md` 使用指定的合并提交消息。`--body-file -` 从标准输入读取。仅指定正文时保留服务端默认标题。立即执行的普通合并和 squash 支持自定义消息。自动合并、队列和 rebase 合并会拒绝自定义消息。客户端在写入前检查 IronForge 的能力声明。

`ifg pr update-branch 42 --rebase --expected-head SHA --dry-run` 检查源和目标提交、授权和逐个提交的重放结果。去掉 `--dry-run` 后在服务端把源分支更新到重放后的提交。客户端从就绪状态取得 base SHA，服务端在源分支写入前复核两端 SHA；分支移动或遇到冲突时返回原因。fork 场景要求账号、令牌均可写两仓，并遵守源分支保护。服务端以当前 base 为新父链并保留重放提交的作者和消息。需要强制更新的分叉历史必须符合源分支保护。默认更新策略仍是在同仓源分支创建一个合并提交。

真实端到端测试使用隔离的 IronForge 构建和本工作树编译的 CLI。

```sh
export CARGO_BIN_EXE_ifg="$PWD/target/debug/ifg"
export IFG_E2E_URL="http://127.0.0.1:PORT"
export IFG_E2E_BUILD_COMMIT="FULL_IRONFORGE_SHA"
cargo test --locked -p ifg-e2e --test p1_pr_review_flow -- --ignored --nocapture --test-threads=1
```
