# 高级检索和工作台筛选

## Issue 和 PR

```sh
ifg search issues "连接失败" --project name:Roadmap --project-org platform --match title,comments --json
ifg search prs --no-project --locked=false --commenter @me --comments '>=2' --json
ifg search issues --closed '2026-12-01..2026-12-07' --items --jsonl
```

- `--project` 沿用 `ifg projects` 的选择规则。接受正整数 ID、`id:ID`、`name:NAME` 和精确名称。默认使用个人项目命名空间，`--project-org ORG` 显式选择组织。服务端按稳定项目、对象和当前源仓 ID 关联。转移 Issue 后，结果使用目标仓库。项目名称歧义时用 ID。
- `--no-project` 只筛选调用者当前看不到任何已建立项目关联的对象。已归档的项目条目仍保有链接。不可访问的项目不会排除对象，也不会作为命中返回。个人和组织项目选择按当前项目权限复查。组织成员、受限令牌与 Agent 所有者继续遵循各自现有的访问边界。仓库受限 PAT 不能执行全局搜索，即使传了仓库限定符。
- `--locked` 或 `--locked=true` 匹配锁定讨论，`--locked=false` 匹配未锁定讨论。Issue 读取讨论锁字段，PR 读取讨论锁记录。
- `--commenter` 匹配实际评论作者，支持 `@me`。只指派、发起 PR 或提交空正文评审的用户不会匹配。Issue 的每条评论计为一条。PR 的每条非空评审正文和每条行内评论分别计数，评审撤回记录不计数。没有评论时 `--comments 0` 匹配。
- `--closed` 只匹配当前已关闭且有关闭时间的 Issue、当前关闭且未合并的 PR。`--state closed` 匹配状态。`search prs --merged` 使用单独的合并时间。日期使用 UTC 整日，支持 `YYYY-MM-DD`、`A..B`、`>=A`、`>A`、`<=B`、`<B`。精确日和区间端点包含整天，严格比较跳过端点日，缺少时间的对象不匹配。
- `--match title,body,comments` 要求有查询文本。任一选定字段包含该字面文本即命中。空正文不匹配，`%`、`_` 按普通字符处理。省略选项沿用本来使用的全文和标题/正文检索。显式字段匹配对 Unicode 文本按数据库的大小写折叠规则比较。
- 不同选项取交集，`--project` 与 `--no-project` 互斥。服务端在统计、排序和分页前执行条件。分页对象中的总数是过滤后的总数，无匹配时结果数组为空。项目检索还会复查各页，发现结果变化时以非零退出，调用者可重试完整命令。

## 仓库、代码和提交

```sh
ifg search repos --license MIT --forks '>=10' --topics '2..5' --size '1..1048576'
ifg search code "CONFIG" --scope-repo example/api --scope-repo example/worker --extension rs --size '1..4096' --match both
ifg search commits -R example/api --author-email ci@example.invalid --committer-date '>=2026-12-01' --merge=false
```

- 仓库的 `--license` 匹配已记录的许可证标识，忽略大小写。空值不会匹配。`--forks` 使用仓库已有计数，`--topics` 使用存储的主题数量，兼容 JSON 数组和旧版逗号列表。未填写主题的仓库计为零。`--size` 按默认分支最新可用观测的文件总字节数筛选。同一个 Git blob 出现在多个路径时，按各路径分别计数。观测仅统计普通和可执行文件，不含历史、符号链接、子模块、附件和外部 LFS 实体。Git 中的 LFS 指针文本按其 blob 字节计入。空树的完整观测为零，未初始化、过期或扫描失败的仓库没有可用观测。后台每轮最多检查 8 个仓库，每仓最多遍历 25,000 个树条目。启动后逐批检查并复用同一提交的已有字节数，每 5 分钟安排刷新，15 分钟后排除过期结果。默认分支变更会使旧分支观测失效，正常推送在后置钩子内使旧提交观测失效。镜像或其他路径直接改动存储时，由后台周期性复查反映变化。
- 代码的 `--extension` 匹配最后一段后缀，忽略大小写，可带一个前导点。`--size` 用未压缩 Git blob 的实际字节数。`--match content|path|both` 控制查询匹配文件正文、仓库相对路径，或匹配两者任一。结果每文件最多一条，`match_location` 可为 `content`、`path` 或 `both`，正文命中带从 1 开始的第一处行号。路径单独命中时省略行号。使用任一新增选项会启用有界 Git 树读取，无 `--ref` 时读取默认分支。它沿用 10,000 树条目、32 MiB 扫描以及单文件 1 MiB 的限制。
- 提交的 `--author-email` 使用 Git 作者邮箱精确匹配，忽略 ASCII 大小写。`--committer` 匹配提交者名称或邮箱的子串。用于匹配的身份来自 Git 记录。`--author-date` 和 `--committer-date` 按各自时间戳转换到 UTC 的日期比较。缺少或无法读取时间的记录不匹配对应日期条件。`--parent` 匹配完整的直接父提交 SHA。`--merge` 匹配至少有两个直接父提交的记录。`--merge=false` 匹配其他记录，包括根提交。启用这些条件时，最多检查 2,000 个提交，截断继续用 `truncated` 表示。
- 数值条件支持 `N`、`A..B`、`>=N`、`>N`、`<=N` 和 `<N`。区间端点包含在内，允许省略一端。代码和提交继续保留单仓结构化结果形状与显式跨仓的分页对象。任一跨仓读取或权限复查失败，整次命令失败且不输出部分结果。服务端未确认新增条件时，客户端拒绝输出。

## Status 和本地筛选器

```sh
ifg status --exclude example/archive --exclude example/paused --save-filter active --json
ifg status --use-filter active --json
ifg search issues --project id:123 --assignee @me --save-filter mine --json
ifg search issues --use-filter mine --items --json
```

`status --exclude OWNER/NAME` 自动选择跨仓工作台模式。最多提交 32 个仓库，按当前仓库路径忽略 ASCII 大小写比较。可以与 `--org` 组合。服务端在分页前排除仓库，分区、仓库和组织统计都反映排除后的集合。与仓库无关的通知仍可返回。任一分区未确认条件或无法完整读取时返回错误。

`status` 与 `search repos|issues|prs` 可以用 `--save-filter NAME` 保存一次成功查询的筛选条件。名称由不区分大小写的英文字母、数字、连字符或下划线组成，每个命令类型下最多 64 个字符。筛选器保存在配置目录的 `saved-filters-v1` 子目录，按实例 URL、登录账号的稳定 ID 及命令类型隔离。原有配置文件格式及凭据存储方式保持兼容。保存只写筛选定义，拒绝覆盖同名文件。不要在查询文本里传入凭据。删除对应的本地 JSON 文件即可移除筛选器。复用时重新取身份并执行服务端授权，`@me` 在查询时解析，项目选择保存已解析的稳定 ID。`--use-filter` 可与原有输出选项和新的 `--limit` 组合，同时使用其他筛选条件会报参数错误。

现有输出形状与结构化选项见 [JSON 兼容契约](json-compatibility.md) 和 [P1 搜索与输出](p1-search-output.md)。

## 隔离验收

先编译本工作树的 `ifg`，从待测服务端提交的干净 Git 归档构建临时镜像，并在回环地址启动测试实例。使用该实例的 URL 和完整提交 SHA 运行：

```sh
CARGO_BIN_EXE_ifg="$PWD/target/debug/ifg" \
IFG_E2E_URL="http://127.0.0.1:<port>" \
IFG_E2E_BUILD_COMMIT="<full-server-commit>" \
cargo test --locked -p ifg-e2e --test p1_query_filters -- --ignored --nocapture --test-threads=1
```

测试要求服务端报告相同的完整构建提交及 `build_dirty=false`。集成 E2E 分发器时，将 `--query-filters` 映射到 `p1_query_filters` 测试 target，并传入本地编译的 ifg 与待验镜像的完整构建提交。

重启验收需要固定回环端口、独立数据卷和专用容器。在测试容器上加 `com.openai.ifg.query-filters-test=true` 标签，并将容器名传给 `IFG_QUERY_FILTERS_RESTART_CONTAINER`。测试会核对标签，重启该容器，并重新查询同一仓库的大小。未设置该变量时，大小测试仍验证首次采样和推送后的重新采样。
