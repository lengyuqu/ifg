# JSON 兼容契约（1.x）

本契约从 1.0 生效；当前版本的实现和测试提前遵循它。适用于明确支持 `--json` 的命令，以及默认输出 JSON 的协作命令。README 列出不支持结构化输出的命令。它约束 ifg 在相同参数和相同服务端响应下的转换，不冻结 IronForge 服务端 API，也不保证不同版本服务端返回相同字段或数据。

## 主线增量

- [恢复与附件](p1-recovery.md)使用独立的完成、失败和可恢复步骤。查看恢复命令后，仅重试未完成的操作。
- [PR 编辑](p1-pr-review-flow.md)在变更评审人后回读 `requested_reviewers`。同一操作带附件时，保留已确认的评审人和元数据。
- [搜索](p1-query-filters.md)保留既有字段投影语义。仓库默认分支的文件字节数来自后台采样，过期与未知样本不会按 0 参与筛选。
- [脚本控制](p1-cli-automation.md)中的 `ci view --exit-status` 不更改 JSON 结构。`variable set --env-file` 逐项报告成功与失败名称，不返回值。调试重跑依赖服务端与 Runner 的对应能力。

## 输出和版本规则

- 成功的结构化输出是 stdout 上一个完整 JSON 值；进度、警告和诊断写 stderr。`doctor` 的检查失败时可以输出 JSON 检查结果并返回非零；其他失败不保证 stdout 含 JSON。stdout 写入失败返回非零，消费者提前关闭管道的 BrokenPipe 视为正常结束。
- JSON 是解析后的值，不保证原始字节、空白、对象键顺序或转义格式。客户端和脚本应解析 JSON，忽略不认识的字段；数组顺序反映服务端结果及命令的筛选和截断，不保证跨请求数据不变。
- 从服务端取得的原始资源对象保留字段及 JSON 值，包括未知字段；不通过展示用 DTO 重新序列化。服务端增删字段、改变类型或权限导致的变化由服务端契约决定，ifg 不承诺补齐缺失字段或固定枚举值。下文列出的客户端组合字段覆盖同名服务端字段。
- 1.x 中，ifg 不主动删除或重命名下文承诺的客户端字段、改变其类型或含义、改变已支持命令的顶层 JSON 形状，或丢弃应保留的服务端字段；添加字段及新的枚举值允许。破坏这些保证须留待下一主版本，或引入明确的版本化输出并提供迁移说明。安全修复若必须打破兼容，需在发布说明中明确影响和迁移方法。

## 命令转换

`search prs --assignee USER` 和 `--no-assignee` 在服务端分页前匹配完整的 PR 指派列表。客户端分别要求服务端确认 `pr_assignee` 和 `no_assignee`，未确认时返回非零；两项互斥。

显式 `search code` / `search commits --scope-repo OWNER/NAME` 启用跨仓模式，`--json` / `--jq` 默认接收含 `results`、`total`、`page`、`per_page` 和 `truncated` 的对象；`--items` 将输入改为 `results` 数组。代码结果带 `repository`、`repo_id` 和 `commit_sha`，提交结果带 `repository`、`repository_id` 和 `sha`。显式指定 `--owner USER_OR_ORG` 使用相同结构。原有单仓输出形状不变。资源上限、截断和失败规则见 [指定仓库检索](p1-search-output.md)和[按所有者检索](p2-owner-search.md)。

| 命令 | 1.x 输出契约 |
| --- | --- |
| 一般资源列表 | JSON 数组，按服务端顺序合并请求到的页面，再按命令过滤和限制；分页元数据不输出，空列表为 `[]`。具体默认值及筛选含义由命令帮助定义。 |
| `issue transfer` | 保留服务端转移结果。写入前要求仓库详情明确声明 `supports_issue_transfer_identity: true`，旧服务端缺少该能力时拒绝发送 POST。已转移的编号只在读取时重定向。历史编号冲突返回 HTTP 409，`kind=conflict`、`reason=issue_number_ambiguous`，核实 Issue ID 后再操作。 |
| `issue edit` | 单个编号且非 `--dry-run` 时输出服务端 PATCH 响应对象原样。多个编号或 `--dry-run` 时输出数组，每项含 `number`、`ok`；成功项含 `issue`（服务端响应对象）或 `dry_run: true` 与 `changes`（计划结果，关系参数以 `parent`/`add_children`/`remove_children`/`add_blocked_by`/`remove_blocked_by`/`add_blocks`/`remove_blocks` 出现；清空父项时 `parent` 为 null），失败项含 `error`（与失败错误对象相同字段）。部分失败仍输出完整数组，进程返回非零并在 stderr 输出错误对象。 |
| `issue create`（不带 `--attach`） | 服务端创建响应对象原样。显式关系快捷参数由服务端原子写入，响应形状不变。 |
| `issue create`（带 `--attach`） | 多步写入报告对象：`ok` 布尔、`issue`（服务端创建响应原样）、`attachments`（已上传成功的服务端附件对象数组）、`completed`（步骤名数组，如 `issue`、`attachment:NAME`）、`incomplete`（每项含 `file`、`name`、`error`，错误字段同失败错误对象）、`partial` 布尔（存在未完成项时为 true）与 `recovery`（不含凭据的 `ifg issue attachment upload` 重试命令数组）。任一上传失败仍先输出完整报告，退出码非零并在 stderr 输出错误对象。写入前校验文件存在、类型、大小与文件名。 |
| `issue template list` | 服务端 `GET …/issue_templates` 的模板数组原样保留（含未知字段；每项含 `name`、`title`、`about`、`labels`、`assignees`、`ref`、`content`、`file_name`，表单模板可带 `form`）。旧服务端 404/HTML 明确报不支持。 |
| `issue comment` | 普通创建、`--edit-last` 与 `--edit-last --create-if-none`（无自己的评论时创建）在未带 `--attach` 时输出服务端评论响应原样；`--delete-last` 成功输出 `{"deleted":true,"id":<comment_id>}`。带 `--attach` 时输出多步报告对象：`ok`、`action`（`created`/`updated`）、`comment`（评论响应原样）、`attachments`、`completed`（含 `comment:<action>` 与 `attachment:NAME`）、`incomplete`、`partial`、`recovery`；部分失败仍输出报告并返回非零。 |
| `issue artifact list` | 制品元数据数组，按 ID 升序排列。每项包含 `id`、`issue_id`、`kind`、`title`、`version` 和创建、编辑者及时间。 |
| `issue artifact create`、`issue artifact view`、`issue artifact edit` | 单个版本对象，包含列表元数据及 `body` 或 `url`。查看时可用 `--version` 读取已保存的版本。 |
| `issue attachment list`、`issue attachment view`、`issue attachment upload`、`pr attachment list`、`pr attachment view`、`pr attachment upload` | 对应附件的服务端响应原样保留（列表/查看/上传响应）。`issue attachment` 子命令带 `--comment` 时 NUMBER 指 Issue 评论 ID，使用 `/issues/comments/{id}/assets` 路由；`pr attachment` 带 `--comment` 时使用行内评审评论 ID，走 `/pulls/comments/{id}/assets`，不使用评审 ID 或 PR 编号。 |
| `issue attachment delete`、`pr attachment delete` | 删除前需要确认或 `--yes`，成功输出 `{"deleted":true,"id":<attachment_id>}`。 |
| `issue attachment download`、`pr attachment download` | 对象含 `id`、`name`、`size`、`path`（实际写入的本地路径）。 |
| `label clone` | 数组，每项含 `name`、`action`（`created`/`updated`/`unchanged`/`skipped`/`failed`）、`dry_run`、可选的 `id`；失败项含 `error`（与失败错误对象相同字段）。部分失败仍输出完整数组并返回非零。 |
| `issue relation NUMBER`、`issue relation view` 和四个关系写命令 | 同一仓库内的直接关系对象。含 `parent`（无父项时为 null）、`children`、`blocks`（本项阻塞的 Issue）、`blocked_by`（阻塞本项的 Issue）和本项 `updated_at`。修改返回操作后的关系，重复设置、重复解除不产生新事件。未知字段保留。创建和编辑关系前检查仓库详情的 `supports_issue_relation_writes`，非 true 时拒绝写入。`issue create` 的 `--parent`/`--child`/`--blocks`/`--blocked-by` 与 `issue edit` 的关系参数提交到同一版本保护、防环与仓库锁事务中，创建失败不会留下 Issue。 |
| `issue view --comments`、`pr view --comments` | 对应资源对象的 `comments` 被评论接口的数组覆盖，包含空数组；评论请求失败时命令失败。 |
| `release list` | 服务端 Release 原始对象数组；客户端在 `--limit` 截断前完成 `--exclude-drafts`/`--exclude-pre-releases` 过滤与按 `created_at`（同值按 `id`）的升/降序排序。 |
| `release view` | Release 原始对象的 `assets` 被附件接口的原始数组覆盖。省略 TAG 时优先选择已发布稳定版中带 `is_latest:true` 的显式默认版；无显式标记或标记落在草稿/预发布上时回退到最新已发布正式版（非草稿、非预发布，跨分页比较 `created_at` 并以 `id` 打破同时间平局）；显式 TAG 精确匹配。 |
| `release create` | 输出服务端创建响应；指定附件时，`assets` 被本次成功上传的原始附件对象数组覆盖。上传失败返回非零，不输出不完整的成功结果，已创建资源不会自动回滚。`--target` 传入服务端解析为精确提交 SHA；`--notes-from-tag`/`--fail-on-no-commits` 在写入前完成读取与校验。`--latest` 发送 `is_latest:true` 并要求响应 `is_latest:true`；写入前要求仓库详情明确返回 `supports_release_latest:true`，不支持时拒绝创建。不能用 `--draft`/`--prerelease` 搭配。 |
| `release edit` | 输出更新后的 Release；`--latest` 发送 `is_latest:true`，`--latest=false` 清除标记并恢复自动选择，省略则保持原标记（转草稿/预发布时服务端自动清标记）。指定或清除前都检查 `supports_release_latest`，响应缺少 `is_latest` 或与请求不一致时返回非零。 |
| `release download` | 不输出结构化对象（仍拒绝 `--json`/`--template`）。成功时仅向 stdout 写人类可读行；`--output -` 时 stdout 只有校验通过的原始字节、提示写入 stderr。失败时保留已成功文件且不留下本次临时文件。 |
| `release verify --remote` | `integrity_scope` 标明校验范围。默认只核验清单和标签，`remote_content.status` 为 `not_checked`。加 `--remote` 时逐件报告实际存储摘要和大小，状态为 `verified`、`failed` 或 `no_assets`。只返回元数据、内容丢失、大小或摘要不一致均失败，且不会回退成普通下载。发布者信任独立报告；`--remote` 只读且不增加下载计数。 |
| `release verify`、`release verify-asset` | 校验报告对象，校验失败时仍将包含 `status:"failed"`、`failures` 的完整报告写到 stdout 并返回非零。默认保持旧字段：`attestation.status:"unsupported"`、`publisher_trust:"unverified"`、`signature_validity:"not_checked"`、`publisher_proof.status:"not_checked"`，不请求证明接口。显式 `--attestation`/`--require-attestation` 时新增 `content_digest`、`signature_validity`、`publisher_trust`、`build_provenance`（`status:"not_attested"`）与 `publisher_proof`（`status` 为 `verified`/`unsigned`/`unsupported`/`invalid_signature`/`untrusted_key`/`stale`/`manifest_unavailable`/`error`，含 `records` 逐条签名与清单对比、`trusted_publishers`）；`--trust-file`（TOML v1）提供本地受信 Ed25519 公钥，服务端返回的公钥不自动受信。`--require-attestation` 在缺证据/不合法/不受信/过期时把失败写入 `failures` 并返回非零；非严格只报告不改变退出码。 |
| `release manifest [TAG]` | 恒输出信封 JSON 对象：`schema:"ironforge.release-manifest-envelope.v1"`、`manifest`（v1 规范清单）、`manifest_sha256`（待签字节 SHA-256 十六进制）、`signing_input_base64`（精确待签字节）。`--output` 写规范清单 JSON，`--tbs-output` 写精确待签字节；目标未固定为提交 SHA 或资产缺合法 SHA-256 时失败。只读。 |
| `release attest TAG` | 读取 `--manifest` 导出的清单、`--public-key`/`--public-key-file` 公钥与 `--signature-file` 原始/base64/hex Ed25519 签名，本地先验签再 `POST …/attestations`；输出服务端保存的证明对象（含 `id`、`manifest_sha256`、`current:true`、`trust:"not_evaluated"`）。旧服务端 404 明确报不支持。 |
| `release attestations [TAG]` | 对象含 `release_id`、`tag_name`、`live_manifest_sha256` 与 `attestations` 数组；每条在服务端记录上附加本地计算的 `signature_valid`、`manifest_digest_matches`、`current_manifest_match`、`key_fingerprint`，`trust` 恒为 `not_evaluated`。`current` 为客户端按当前清单重算的匹配结果（无法构建当前清单时保留服务端提示于 `server_current`）。只读。 |
| `status` | 对象含 `repository`、`branch` 字符串，`pull`（对象或 `null`）、`runs` 数组、`scanned_runs` 非负整数；嵌套资源为服务端原始对象。对于已关联的 `pr checkout` 分支，`pull` 按本仓库记录的 PR 编号识别，`runs` 按该开放 PR 当前头提交匹配，没有可用头提交时为空。detached PR 检出（工作树标记匹配）时 `branch` 为 `"(detached)"`，仍按标记识别 `pull` 和 `runs`；未关联的 detached HEAD 不扫描 runs。 |
| `status --all`、`status --org` | 跨仓对象含 `scope`（`all`/`org`）、`org`（字符串或 `null`）、`complete` 布尔、`sections` 对象（键为 `assigned_issues`、`requested_reviews`、`authored_pulls`、`failed_ci`、`pending_ci`、`unread_notifications`），每个区块含 `status`（`ok`/`forbidden`/`unavailable`/`incomplete`/`error`）、`empty`、`items`、`total`（有计数时）和 `error`；另含按仓库与组织的汇总数组 `repositories`、`organizations` 及 `errors`。`status` 区块为 `ok` 且 `items` 为空才表示空列表；`forbidden` 表示无权限，`incomplete` 表示旧服务端回退到摘要预览（stdout 不伪装完整，stderr 有提示），`unavailable` 表示能力缺失。部分结果 `complete` 为 `false`，退出码仍为 0；全部失败或全部无权限时返回非零。每个可读区块由 `GET /users/me/work-items` 在分页前完成授权、筛选与稳定排序，结果不含不可见仓库的行或计数。`--org` 隐含 `--all`，无需 Git 工作区。 |
| `issue status` | 与 `status --all` 相同的跨仓结构，只含 `assigned_issues` 区块，并在顶层额外给出该区块的 `section`、`status`、`items`、`total`、`empty`、`error`。旧服务端回退到摘要时区块状态为 `incomplete`。 |
| `pr status --all`、`pr status --org` | 与 `status --all` 相同的跨仓结构，只含 `requested_reviews` 与 `authored_pulls` 区块；不需要 Git 检出。不带 `--all`/`--org` 时仍保持上面的仓库级 `pr status` 形状不变。 |
| `pr checks` | 对象含整数 `number`（请求的 PR 编号）、非空字符串 `head_sha`（PR 的 `head_sha`）和 `status`：`GET …/commits/{sha}/status` 返回的组合状态对象，原样保留服务端字段，不做转换。`--template` 作用于同一对象。默认请求加 `include_ci=true`。通过返回 0，待定返回 8，失败或超时返回 1。`--watch` 只在结束时输出一次结果，超时输出错误。`--report-only` 在成功查询后仍返回 0。`--required` 改用合并预检的必选检查生成同形状结果。PR 缺少 `head_sha` 时失败，且不请求状态接口。 |
| `pr checks --web` | 输出浏览器链接并打开包含 Checks 面板的 PR 会话页。与 `--watch`、检查选项及机器输出互斥。 |
| `pr status` | 对象包含当前分支 `branch`、当前 PR 列表 `current`、本人发起的 `authored` 和本仓库待审列表 `requested_reviews`。仅在新接口分页读取完成时 `requested_reviews_complete` 为 `true`。老服务端回退为过滤后的工作台摘要，该字段为 `false`，同时向 stderr 发出提示。detached 检出且无分支时 `branch` 为 `null`，`current` 仍按工作树标记匹配。 |
| `pr status --conflict-status` | 仓库级和跨仓模式在每条 PR 上增加 `conflict_status`，含 `state`（`clean`、`conflicts`、`undetermined`、`unavailable`）、`strategy`、`reason`、`checks`（`passed`、`not_passed`、`not_required`、`undetermined`）及可用的树合并与检查原因。使用目标仓库默认策略。Rebase 逐提交重放未模拟时保留树合并证据 `tree_state` 并标记 `undetermined`。顶层 `conflict_status_complete:false` 在结果有缺失或无法判定时随报告输出并返回 1。已判定的冲突或尚未通过的检查本身返回 0。每个 PR 最多一个并发任务，最多并发 4 个，单项与整批截止时间分别为 12 秒与 25 秒。省略标志时响应形状和请求数保持原样。 |
| `pr create --dry-run` | 服务端 `dry_run` 预览响应原样保留（含 `dry_run`、`would`、`head_branch_found`、`base_branch_found`、`existing_open_pull_requests`、`not_evaluated`）；不创建 PR、不发布分支。若服务端响应缺少 `dry_run: true`，命令报错。 |
| `pr resolve` | `PATCH …/pulls/{number}/comments/{id}/resolution` 的评论对象原样保留；`--reopen` 发送 `resolved: false`。 |
| `pr suggestion preview`、`pr suggestion apply` | `preview` 返回服务端预览对象：`dry_run` 为 `true`，并含 `head_sha`、`message`、`files`（每项含 `path`、`comment_ids`、`before`、`after`）、`would`、`not_evaluated`，不写入提交或评论状态；旧服务端无预览路由时返回非零并说明未应用。`apply` 返回服务端应用响应原样（单条为 `{comment, commit_sha}`，多条为 `{comments, commit_sha}`）。 |
| `pr queue list`、`pr queue add` | 服务端响应原样保留：`list` 为合并队列条目数组；`add` 为 `{entry, process}` 对象。`pr queue remove` 成功时返回客户端对象 `{"removed": true, "number": <编号>}`（服务端 204）；未入队返回 404 错误而不是成功。 |
| `pr edit` | 仅修改标题/正文/draft/base/里程碑时输出服务端 PATCH 响应对象原样。带 `--add-label`/`--remove-label`/`--add-assignee`/`--remove-assignee` 时，在 PR 对象（有 PATCH 时为 PATCH 响应，否则为 GET 响应）上增加客户端字段 `label_names`（字符串数组）与 `assignees`（字符串数组），服务端字段保持原样。服务端未应用请求的字段（旧端忽略未知字段）或缺少标签/指派路由时命令返回非零，不把未执行当成成功；部分完成时错误消息列出已生效变更和恢复命令。 |
| `pr ready`、`pr ready --undo` | 复用 `pr edit` 的草稿字段更新，输出服务端 PR 对象并核对 `is_draft`。支持当前位置、PR 编号、分支和 URL。 |
| `pr dismiss-review TARGET REVIEW_ID --reason REASON` | 仅接受批准或要求修改的评审。服务端校验 PR 归属和仓库写权限。需要确认或 `--yes`，接受幂等键。已记录的撤销响应写到 stdout。若服务端仍将该批准计入合并门槛，或门槛无法核验，则同时报错并返回 1。 |
| `pr list` | JSON 数组，按服务端顺序合并请求到的页面；`--author`、`--base`、`--head`、`--draft`、`--label`、`--search`、`--assignee` 作为查询参数发送，服务端在授权后、分页前过滤并在 `applied_filters` 中确认每个请求键。旧服务端缺少确认时，除 `--assignee` 外可在全部分页上本地过滤并在 stderr 提示；`--assignee` 无法本地判断时明确报错，不静默丢弃该条件。 |
| `pr timeline` | 事件数组，按服务端分页顺序合并；`--limit` 在合并后截断。`pull_request_opened` 的 `metadata` 含 `is_fork`、`head_repo_owner`、`head_repo_name`。旧服务端忽略分页参数返回完整数组时在 stderr 提示。 |
| `pr commits` | 提交数组（每项含 `sha`、`parents`、`author`、`date`、`message` 等服务端字段），按 `next_offset` 跨页合并并携带首页的 `base_sha:head_sha` 作为 `snapshot`；翻页期间修订变化或分页不前进时报错，不混合两个版本。`--limit` 截断时人类可读输出提示仍有更多提交；fork PR 在人类可读输出中显示 fork 来源。 |
| `pr comment`（普通评论） | 普通创建与 `--edit-last` 输出服务端评论（review）响应原样；`--delete-last` 成功输出 `{"deleted":true,"id":<评论ID>}`；`--create-if-none` 创建时输出服务端响应原样，已存在普通评论时不创建并输出 `{"created":false,"skipped":true,"reason":"comment_exists","comment":<已有评论>}`。`--edit-last`/`--delete-last` 只选择本人最新的普通 PR 评论，忽略他人评论与行内审查线程；没有本人评论时返回退出码 8 并说明最新评论属于他人。行内评论/回复/建议的输出不变。 |
| `issue comment --editor`、`pr comment --editor`、`pr review --comment/-c` | 编辑器或显式评审标志只改变正文来源或动作选择。保留评论、评审和附件的既有输出形状。编辑器保留 Markdown，拒绝空白、`--no-input`、其他正文来源和 `--delete-last`。显式评论评审要求非空正文。 |
| `pr merge --auto --expected-head` | 请求携带 `expected_head_sha`；输出服务端自动合并结果对象，含回显的 `expected_head_sha`（未绑定时为 null）。写入前读取 PR 的 `supports_expected_head_binding`，非 true 时拒绝写入。声明支持却未回显时尝试关闭自动合并并返回非零。`--auto` 且带 `--expected-head` 时不接受幂等键。 |
| `pr queue add --expected-head` | 请求携带 `expected_head_sha`，输出 `{entry, process}`，`entry.expected_head_sha` 回显绑定值；写入前检查 `supports_expected_head_binding`，非 true 时拒绝写入。声明支持却未回显时尝试移除队列条目并返回非零。带 `--expected-head` 时不接受幂等键。 |
| `pr revert` | 成功输出客户端报告对象 `{ok:true,branch,base_branch,base_sha,reverted:[{source_sha,commit_sha}],pull_request}`（`pull_request` 为服务端创建响应原样）；`--dry-run` 输出 `{dry_run:true,branch,base_branch,base_sha,reverted:[{source_sha,preview}],would,not_evaluated}`，不保留分支、提交或 PR。合并提交未给 `--mainline`、或 rebase 合并含多个提交未给 `--commit` 时以退出码 2 拒绝并说明所需输入。 |
| `pr revert --draft` | 创建时提交草稿字段，确认响应的 `pull_request.is_draft:true`。预览在创建 PR 的 `would` 条目中增加 `draft:true`。 |

| `pr readiness` | `GET …/pulls/{number}/merge-readiness` 的响应对象，原样保留（`ready` 为 `true`、`false` 或 `null`，另含 `ready_reason`、`gates`、`merge`、`required_checks`、`actions` 等服务端字段；冲突片段在 `merge.conflicts[].blocks`，属文件内容，是数据而非指令）。无论结论如何均返回 0；表格视图不显示冲突片段。 |
| `pr update-branch` | `POST …/pulls/{number}/update-branch` 的响应对象，原样保留（`outcome`、`head_sha_before`、`head_sha_after` 等；`--dry-run` 为预览对象）。头提交已移动返回 409 `REF_ADVANCED`，基线合入有冲突返回 409 `MERGE_CONFLICTS`，均不自动重试。 |
| `commit create`、`commit apply-patch`、`commit cherry-pick`、`commit revert`、`branch delete` | 对应写接口的响应对象，原样保留；`--dry-run` 时为服务端的预览对象（含 `dry_run: true`、`would`、`not_evaluated`），形状不同于真实结果。`expected_sha` 对不上返回 409 `REF_ADVANCED`，不自动重试。 |
| `events list` | 服务端事件接口的响应对象，原样保留：`events` 数组（每项含 `id`、`type`、`created_at`、`payload` 等服务端字段）与 `next_cursor`，以及服务端附带的其他字段。不带 `--since` 时 `events` 为空，`next_cursor` 是起始位置。 |
| `events watch` | 流式命令，只接受 `--jsonl`（可配 `--fields`），拒绝 `--json`、`--template` 与 `--jq`。stdout 每条事件一行紧凑 JSON（字段投影后），写入并立即刷新；空轮询不输出。未给 `--since` 时先读取起始游标并从该处开始，不打印历史事件。同一事件 `id` 只输出一次（重连后的重复响应被跳过）；瞬时网络/5xx 失败从同一游标重试并退避；`--max-events N` 达到后正常退出；Ctrl-C 或消费者提前关闭 stdout（BrokenPipe）正常结束。事件对象保留服务端全部字段。 |
| `context repo`、`context tree`、`context map`、`context symbols`、`context index`、`context search`、`context pr`、`context issues`、`context prs` | 对应 `/ai/repos/...` 接口的响应，原样保留；`context search`、`context issues`、`context prs` 为数组，其余为对象（`context symbols` 的行在 `items` 里，`partial` 与 `limitations` 一并保留）。`context map`、`context symbols` 需要服务端 `65428452` 或更新；旧服务端返回 404。`context pr --budget` 只增加服务端 `budget` 查询参数，不改变响应形状；不带 `--budget` 时不发送该参数。 |
| `capabilities` | 服务端 capabilities 响应对象，原样保留；带 `-R` 时为仓库级响应。`--has` 不产生 stdout 输出，只用退出码表示结果。 |
| `notifications count` | 对象含非负整数 `unread_count`。 |
| `agent list`、`agent create`、`agent view`、`agent edit`、`agent token list`、`draft list`、`draft create`、`draft extend`、`draft close`、`notifications prefs list`、`notifications prefs set` | 对应接口的响应，原样保留（`agent list`、`agent token list`、`draft list` 为数组，其余为对象；`prefs` 为含 `default_enabled` 与 `preferences` 的对象）。`agent token revoke` 的响应为 `null`（服务端 204）。 |
| `agent token create` | 服务端响应去掉 `token`（密钥只写入 `--token-file`，不出现在任何输出里），并增加 `token_file`（写入路径）；其余字段原样保留。 |
| `ci runs` | 服务器原始流水线对象数组（一般资源列表规则），按服务端顺序保留 `workflow_id`、`triggered_by_username`、`attempt` 等字段；`--branch`/`--status`/`--event`/`--commit`/`--workflow`/`--user`/`--created` 由服务端分页前筛选（新服务端在响应中附 `applied_filters`），旧服务端忽略 `--commit`/`--created` 时本地过滤并在 stderr 说明；缺少 `workflow_id` 时 `--workflow` 失败，缺少 `triggered_by_username` 时 `--user` 明确失败（不返回未过滤结果）。 |
| `ci view [--log-failed] [--attempt N]` | 服务端流水线详情对象原样保留（含各 job 的 `failure_summary` 与 `log`；新服务端另含 `pipeline.attempt`、`attempt_source`、`attempt_count`，指定 `--attempt` 时带 `historical` 与 `artifacts`）。`--job` 只改变人类可读输出与 `--log` 的作业选择（JSON 仍为详情对象原样）；`--log-failed` 只影响人类文本，每个失败 job 增加有界摘要段；`--log` 输出脱敏日志文本（仅 stdout 日志、头部在 stderr），拒绝结构化输出；`--web` 拒绝结构化输出并只打开浏览器 URL。旧服务端忽略 `attempt` 且缺少 `pipeline.attempt` 时以非零退出并提示 predate，不把当前结果当作历史尝试。 |
| `ci delete` | 成功输出 `{"id":<id>,"deleted":true,"artifacts_deleted":<n>}`；运行中返回 409（退出码 1），无写权限 403（退出码 4），不存在/旧服务端 404/405（退出码 8，提示可能 predate）；`--no-input` 未带 `--yes` 退出码 2 且不写入；交互取消退出码 0、不输出 JSON。 |
| `ci environment list\|create\|update\|delete` | `list` 返回服务端环境数组原样；`create`/`update` 返回服务端环境对象原样；`delete` 成功输出 `{"id":<id>,"deleted":true}`，交互取消退出码 0。更新先读列表按 id 或精确名称定位，再 PUT 合并后的完整配置；重名/非法审批配置在请求前退出码 2；旧服务端 404/405 退出码 8 并提示可能 predate。 |
| `ci retention show\|set\|preview\|cleanup` | `show`/`set` 返回服务端策略对象 `{artifact_retention_days, cache_retention_days}` 原样；`preview` 返回 `{artifact_retention_days, cache_retention_days, artifacts, caches, artifact_count, cache_count, artifact_bytes, cache_bytes}`（只读）；`cleanup` 返回 `{artifacts_deleted, caches_deleted, failures}`，需 `--yes` 或确认；旧服务端缺少预览路由时退出码 8 并提示可能 predate。 |
| `secret set`（带 NAME）、`secret import --file FILE`（或不带 NAME 的 `secret set --file FILE`） | 单值成功返回服务端 Secret 元数据对象原样（不含值）；批量导入输出客户端汇总对象：`requested`、`succeeded`（每项 `name`、`response`）、`failed`（每项 `name`、`kind`、`http_status`、`message`）、`complete`、`partial`。整份 dotenv 在任何请求前完成校验；任意失败返回非零但完整汇总仍输出到 stdout；明文值不进入任何输出或错误。 |
| `cache list [--created FILTER] [--ref REF]` | 默认返回原缓存数组。指定 `--ref` 或 `--branch` 时使用 v2 库存，保留 `refs` 并增加 `ref_scope`（`exclusive` 或 `shared`）。跳过历史未知项并在 stderr 报告数量。先筛选后截断。旧端不支持时明确失败。原始 key 不可查询。 |
| `events wait` | 单个结构化结果对象：`resource`（`kind` 及 `number`/`id`/`tag`）、`types`、`state`（`merged`/`closed`/`success`/`failure`/…/`published`/`deleted`/`timeout`/`cancelled`）、`matched`、`timed_out`、`cancelled`、`already_terminal`、`cursor`、`cursor_expired`、`event`（触发事件原样或 `null`）、`resource_state`（复查时的资源原样或 `null`）、`elapsed_seconds`。退出码：0 成功终态，1 失败终态或超时，4 权限被拒，8 资源不存在，130 Ctrl-C；等待失败/超时/取消时仍先输出完整结果对象，再在 stderr 输出错误。 |
| `ci watch` | stdout 是终态流水线详情对象，与 `ci wait` 相同；进度快照只写 stderr。退出码与 `ci wait` 一致（成功 0，失败/取消/阻塞/未知/超时非零）。`--compact` 只改变 stderr 进度内容。 |
| `run watch` | stdout 和进度快照与 `ci watch` 一致。`--exit-status` 将失败或取消的终态变成非零退出码。人工门禁、请求失败、未知状态和超时始终返回非零，超时、请求失败和未知状态时 stdout 为空。 |
| `run list`、`run view`、`run rerun`、`run cancel`、`run delete`、`run download` | 分别沿用 `ci runs/view/retry/cancel/delete/download` 的输出。`run view --verbose` 增加人类可读的作业明细，结构化输出仍为原始流水线对象。 |
| `ci retry <id>`、`ci retry <id> --job`、`ci play`、`ci approve` | 对应服务端写接口的响应对象，原样保留。 |
| `ci retry <id> --failed` | 客户端汇总对象：`pipeline_id`、`requested`、`succeeded`（每项 `job_id`/`name`/`response`）、`failed`（每项 `job_id`/`name`/`kind`/`http_status`/`message`，`kind` 含 `dependency`、`state_changed` 等）、`complete`、`partial`。任一项失败时命令返回非零，但完整汇总仍先写到 stdout。 |
| `ci download`（单制品） | 结果对象含 `id`、`job_id`、`name`、`size`、`pipeline_id`、`path`、`created_at`、`expires_at`。 |
| `ci download --pattern` | 成功时是上述结果对象数组（按服务端制品顺序）；任一制品失败时命令返回非零，不输出成功 JSON 数组，已在失败前完成的文件保留且无 `.part` 残留。 |
| `search`（旧形式与 `search repos/issues/prs/wiki`） | 以首个响应对象为基础，`results` 替换为跨页合并并按 `--limit` 截断的数组；如果首个响应有 `total`，使用最后取得页面的 `total`（非数字时为 0）；其余首屏字段保留，因此 `page` 等元数据仍描述首屏。每项含服务端字段 `result_type`（`repo`/`issue`/`pull`/`wiki`）、`id`、`title`，以及可选的 `excerpt`、`repo_owner`、`repo_name`、`state`、`number`。`search issues` 与 `search prs` 的 `result_type` 分别是 `issue` 与 `pull`，因此同编号的 Issue 与 PR 不会混淆。显式 `--items` 时上述完整分页包络改为输出合并并截断后的 `results` 数组本身（`--json`/`--fields`/`--jq` 作用于该数组，`--jsonl` 每个结果一行）；未带 `--items` 时 `--json` 与 `--jsonl` 保持分页包络形状。搜索过滤在服务端分页与 `--limit` 之前完成（先应用仓库可见性/权限再计数与分页）：`search prs --review-requested USER`、`--checks pending|success|failure`、`--no-label` 与 `search issues --no-assignee`、`--no-label`；`review-requested` 只匹配开放 PR 上尚未被当前头提交的批准/要求修改评审满足的评审邀请（换头后旧评审失效，重新邀请重新生效）；`checks` 使用与 `pr checks` 相同的组合状态含义（存在失败/错误即 `failure`，否则无状态或存在 pending/活动状态为 `pending`，其余为 `success`）。新增条件：`--milestone NAME|none|*` 按同仓库里程碑标题匹配（大小写不敏感）；`--mentions USER` 匹配标题/正文/Issue 评论（PR 另含评审与行内评论正文）中的 `@username` 子串；`--participant USER` 匹配 Issue 的作者、主/附加负责人或评论作者，PR 另含评审人、被请求评审人、评审作者与行内评论作者；`--archived[=BOOL]` 按仓库归档状态筛选；重复的 `--owner NAME`（用户或组织命名空间，任一匹配）限定跨仓范围。`@me` 在客户端解析一次当前用户。响应中的 `applied_filters` 确认服务端实际应用的新条件（`no_assignee`、`no_label`、`review_requested`、`checks`、`milestone`、`mentions`、`participant`、`archived`、`owner`）；客户端在每页核对请求的条件，旧服务端忽略参数时明确失败而非把未过滤结果显示为成功。 |
| `search commits`（单仓模式） | 服务端仓库级提交搜索对象原样保留：`ref`、`commit_sha`、`commits`（每项含 `sha`、`message`、`author`、`author_email`、`date`、`parents`）、`total`、`limit`、`offset`、`truncated`。`truncated` 为真时 `total` 只是下界。 |
| `search code`（单仓模式） | 与 `context search` 相同：`/ai/repos/.../search/code` 的数组原样保留（每项含 `repo_id`、`file_path`、`file_name`、`language`、`snippet`）。 |
| `doctor` | 检查结果数组，每项含字符串 `check`、`status`、`detail` 和字符串或 `null` 的 `hint`；检查集合可随环境或版本增加。 |
| `mcp doctor` | 与 `doctor` 相同形状的检查结果数组（`check`、`status`、`detail`、`hint`）；检查项名称和数量可随版本增加。检查失败时可输出 JSON 并返回非零。 |
| `api --json` | 非分页响应解析为 JSON；空响应为 `null`，非 JSON 报错。`api --paginate --json` 合并分页数据为数组；`api --paginate --slurp --json` 输出按页分组的数组 `[[…],[…]]`（单页数组输出 `[[…]]`）。`--slurp` 与 `--jq`/`--template` 互斥；`--silent` 不写 stdout。`api` 不带 `--json`、`--template`、`--jq` 或 `--paginate` 时原样输出响应字节，不添加换行；`--include` 在同一原始输出前加 HTTP 状态行、响应头与空行，且不能与 `--json`/`--template`/`--jq`/`--paginate`/`--slurp`/`--cache` 同用。`--jq` 只支持 GET，且优于 `--json`。缓存命中也遵循同一输出转换，缓存只影响是否发出网络请求。 |
| `branch list`、`tag list` | 服务端返回的名称字符串数组。 |
| `auth status` | 返回各主机的凭据和权限检查结果，令牌以脱敏形式显示。存在备用账户时，`inactive_users` 列出其用户名。通过仓库验证登录的主机条目包含 `validated_repo`（`OWNER/NAME`），此时 `repo_scope` 表示对该仓库的认证读取检查结果。 |
| `repo fork` | 服务端创建的 fork 对象。`--org` 在请求体发送 `{"org":...}`（不带 `--org` 时保持无请求体调用）；写入前检查仓库详情的 `supports_org_fork`，非 true 时拒绝提交，响应缺少 `org_id` 时也会报错；`--remote` 成功添加本地 remote 后输出同一对象。 |
| `branch create`、`tag create` | 对应创建接口响应对象原样保留（`name`、`sha`、`dry_run:false`）。`--from` 可为短分支/标签名、完整引用或完整提交 SHA。 |
| `branch rename`、`tag delete` | 对应写接口响应对象原样保留；`--dry-run` 输出服务端预览对象（`dry_run:true`）。真实写入锁定预览得到的 SHA，对不上返回 409 `REF_ADVANCED`。 |
| `commit diff` | `GET …/commits/{sha}/diff` 响应对象原样保留（`commit_sha`、`parent_sha`、`files_changed`、`stats`、`files_truncated`）；`--parent N` 作为查询参数发送。 |
| `commit signature` | `GET …/commits/{sha}/signature` 响应对象原样保留；`status` 为 `unknown` 时表示存在签名但验证信息不可用，不会被当作已验证。 |
| `repo star`、`repo unstar`、`repo watch`、`repo unwatch` | 客户端对象 `{"starred": <bool>}` 或 `{"watch_state": <string>}`；无需写入时复用服务端读到的状态对象。加星时发送 `PUT …/star?starred=true` 并核对响应。`--no-input` 与 `--json` 等结构化选项遵循通用规则。 |
| `repo stargazers`、`repo watchers` | 服务端分页 `data` 合并后按 `--limit` 截断为数组，每项保留服务端字段（`user_id`、`username`、`created_at` 等）；`watchers` 只包含 `watching` 状态。 |
| `repo transfer` | 服务端转移响应仓库对象原样保留；确认提示包含完整 `NEW_OWNER/REPO` 目标，非交互需 `--yes`。 |
| `repo mirror status`、`repo mirror set` | 服务端 mirror 对象（已移除 `password_encrypted`，增加布尔 `has_password`）。`set` 对已有配置发 PATCH、不存在时发 POST；密码只从安全输入读取。 |
| `repo mirror sync`、`repo mirror delete` | `sync` 输出服务端响应 `{"status":"sync_triggered"}`；`delete` 输出 `{"deleted":true}`。 |
| `repo push-mirror status`、`repo push-mirror set`、`repo push-mirror sync` | 服务端 push-mirror 对象/同步响应原样保留；`set` 同时给出状态时在保存配置后通过 PATCH 应用状态，若后一步失败错误会说明配置已保存。 |
| `repo push-mirror delete` | 输出 `{"deleted":true}`。 |
| `repo autolink list`、`repo autolink view` | 服务端 autolink 数组或单个对象原样保留（`id`、`key_prefix`、`url_template`、`is_alphanumeric`）。 |
| `repo autolink add`、`repo autolink edit`、`repo autolink delete` | 真实写操作输出服务端创建/更新对象或 `{"id":<id>,"deleted":true}`；`--dry-run` 输出服务端预览对象（`dry_run:true` 与 `would_create`/`would_update`/`would_delete`）。`--no-input` 无 `--yes` 在写入前以退出码 2 拒绝。 |
| `repo edit` | `PATCH` 仓库对象原样保留（含 `topics` 与新的 `settings_version`）；`--add-topic`/`--remove-topic` 先读取当前主题并随 `expected_version` 发送完整 `topics` 数组，版本过期返回 409。 |
| `repo list` | `--topic` 作为查询参数发送并由服务端分页前过滤，响应必须在 `applied_filters` 中确认 `topic`，否则命令失败且不输出未过滤行。 |
| `repo rename`、`repo archive`、`repo unarchive` | 对应写接口的仓库对象，原样保留（含 `archived` 与新的 `settings_version`）；`repo rename` 的 `--expected-version` 过期返回 409，不自动重试。 |
| `repo template list`、`repo template options`、`repo template set` | `list` 与单类 `options` 返回服务端 `{data: [...]}` 对象原样保留；不带 `--kind` 的 `options` 返回按 `gitignores`、`licenses`、`readmes`、`labels` 组合的对象，值为各类 `data` 数组。`set` 返回服务端 `{id, is_template}` 对象。 |
| `repo read-dir` | `--json` 输出服务端 `entries` 数组原样保留（每项含 `name`、`path`、`kind`、`size`、`sha` 及未知字段）；`--template`/`--fields`/`--jq` 作用于该数组。服务端 `truncated`/`is_truncated` 为真、`complete` 为假或缺少 `entries` 数组时失败，不输出部分目录。 |
| `repo read-file` | 默认 stdout 为解码后的原始字节（不加换行，重定向/管道字节与 Git blob 一致）；stdout 为终端时文本先去除终端控制字符，二进制拒绝输出并要求 `--output FILE`。`--output FILE` 原子写入原始字节，文件已存在且无 `--clobber` 时在请求前失败，失败不破坏已有文件且无临时文件残留。`--json`/`--template` 返回服务端 blob 对象原样（`path`、`sha`、`commit_sha`、`size`、`content`、`encoding`、`is_binary`、`truncated`）；带 `--output` 时另加 `output`（实际写入路径）。编码不支持、base64 非法、响应声明截断/不完整或解码长度与 `size` 不符时失败，不输出部分内容。 |
| `workflow view --yaml` | stdout 为工作流源文件的原始字节（不加换行；终端上前先清除控制字符并按文本校验）；从解析工作流定义的同一次列表响应中的 `commit_sha` 读取 blob，分支前移不会换内容。二进制/非文本、路径不安全或返回 blob 提交与固定提交不一致时失败且不输出部分内容；`--yaml` 与结构化输出互斥（退出码 2，不发请求）。 |
| `repo gitignore list`、`repo gitignore view`、`repo license list`、`repo license view` | `list` 返回服务端 `{data: [...]}` 原样；`view KEY` 返回服务端 `{key, name, description, content}` 原样；非结构化 `view` 只打印内容文本（终端控制字符已清理）。旧服务端缺少内容路由（404/HTML）时明确报不支持。 |
| `repo list` | 服务端分页 `data` 合并后按 `--limit` 截断为数组，原字段保留。`--visibility public|private`、`--archived[=BOOL]`、`--fork[=BOOL]` 作为查询参数发送并在服务端分页前过滤；响应必须在 `applied_filters` 中确认请求的每个筛选键，否则命令返回非零且不打印未过滤行。 |
| `repo sync --fork` | 服务端 fork sync 响应对象，原样保留（`source_repository`/`target_repository`、`branch`、`status`、`updated`、`source_sha`、`previous_sha`、`target_sha` 等）。`status` 为 `synced`、`up_to_date` 或 `ahead`；分叉历史或分支保护返回 409，已归档/无权限返回 403，不是 fork 返回 400。 |
| `repo import` | `list` 返回任务数组，其余命令返回任务对象。省略来源令牌字段，并遮蔽含凭据的来源 URL。等待遇到 `partial` 或 `failed` 时输出终态任务，并返回非零。 |
| `repo create`（带 `--source`/`--push`/`--remote`/`--clone`） | 返回报告对象 `{ok, repository, steps, completed, failed, branch, remote, remote_url, clone_dir, recovery}`；`repository` 为服务端创建响应原样，`steps` 记录各步成功/失败，`completed` 为已完成步骤名数组，失败时 `recovery` 为不含凭据的恢复命令数组，退出码非零但报告仍完整输出。不带这些选项时仍输出服务端仓库对象原样。 |
| `repo deploy-key list`、`repo deploy-key view` | 服务端 deploy key 对象原样保留（`list` 为数组；`view` 按当前仓库内 ID 从列表定位并返回单个原始对象），字段含 `id`、`title`、`public_key`、`fingerprint`、`read_only`、`created_by_id`、`created_at`、`last_used_at`。人类可读输出优先显示指纹、权限和最近使用信息。输入拒绝私钥、空输入、多条或混合公钥，错误不回显公钥材料。 |
| `repo deploy-key add` | 服务端创建响应对象原样保留（含 `fingerprint`、`read_only` 等）。默认发送 `read_only: true`，只有显式 `--allow-write` 才发送 `false`。重复公钥（含已注册为账户 SSH Key 的公钥）由服务端返回 409；错误不回显材料。 |
| `repo deploy-key delete` | 成功输出 `{"id":<id>,"deleted":true}`。删除前按当前仓库内 ID 定位，找不到返回 8 且不发送 DELETE；交互取消时不写入并以 0 退出（不输出 JSON 文档）；`--no-input` 未带 `--yes` 时以退出码 2 拒绝且不写入。 |
| `ruleset list`、`ruleset view` | 服务端保护规则对象原样保留，并附加客户端字段 `kind`（`branch`/`tag`）、`model`（`ironforge_branch_protection`/`ironforge_tag_protection`）与 `github_ruleset_equivalent: false`。`list` 返回数组（默认先 branch 后 tag，`--kind` 过滤）；`view` 必须带 `--kind`，按该类型内 ID 定位，找不到返回 8。分支与标签规则不是 GitHub ruleset 模型，ID 仅在同一类型内唯一。 |
| `ruleset check` | 服务端只读预检响应对象原样保留：`model`、`github_ruleset_equivalent`、`kind`、`name`、`ref`、`action`、`decision`（`allowed`/`denied`/`unknown`）、`reasons`、`unknowns`、`matched_rules`、`requirements`、`viewer`、`semantics`；分支另含 `merge`（始终 `evaluated: false`、`decision: "unknown"`，PR 门槛由 `pr readiness` 评估）。检查完成即返回 0；`unknown` 绝不等同于允许；旧服务端 404/405 且无错误码时以非零退出并说明不支持。 |
| `ruleset create`、`ruleset edit` | 服务端写响应对象原样保留，并附加 `kind`、`model`、`github_ruleset_equivalent: false`；`edit` 另含 `concurrency: "unchecked_last_write_wins"`。`edit` 只发送显式指定的字段，未指定字段由服务端保留；服务端无版本前置条件，无法检测并发覆盖。`edit`/`delete` 需交互确认或 `--yes`；`--no-input` 未带 `--yes` 时以退出码 2 拒绝且不写入。 |
| `ruleset delete` | 成功输出 `{"kind":<kind>,"id":<id>,"deleted":true}`；按所选类型和当前仓库内 ID 定位，找不到返回 8。 |
| `ssh-key`、`webhook`、`org team` | 读取和写入返回对应资源的数组或对象。Webhook 输出省略 `secret`。删除和移除成员成功时返回带资源标识和 `deleted` 或 `removed` 的对象。 |
| `board …`、`project …` | `list` 返回服务端看板数组；`view` 返回服务端 `{board, columns}` 对象原样（含 `columns[].column`、`columns[].cards[]` 与每张卡片的 `issue`）；`column list` 返回 `view` 中 `columns` 数组原样；`card list` 返回按看板顺序拼接的 `columns[].cards` 数组（带 `--column` 时为该列的 `cards`），每项保留服务端卡片字段与 `issue`。`create`/`edit`/`column create`/`column edit`/`card add`/`card edit`/`card move` 返回相应写接口响应原样；`card reorder` 返回服务端 `{"status":"ok"}`。删除类命令（`delete`、`column delete`、`card delete`）成功时返回 `{"deleted":true,"id":<id>}`，看板/列删除另含 `columns_deleted`/`cards_deleted`；交互取消时返回 `{"deleted":false}` 且退出码为 0。受影响卡片的警告写入 stderr。 |
| `extension list` | 已安装扩展的数组，每项含字符串 `name`、`path`，以及 `version`、`source`（`"local"`/`"remote"`）、`origin`、`tag`、`executable`（未安装对应信息时为 `null`）和 `error`（可用时为 `null`，否则为不可运行的原因字符串）。损坏的目录同样列出，不会静默消失。读取本地配置目录，不访问网络。 |
| `extension search` | 发现结果数组，每项为客户端对象：`owner`、`repo`、`repository`、`name`（合法 `ifg-<name>` 的扩展名，否则 `null`）、`description`、`topics`、`status`（`compatible`/`candidate`）、`compatible` 布尔、`checks`（`ifg_prefix`、`extension_topic`、`release_found`、`release_published`、`asset_match`、`digest_recorded`、`archived` 布尔）、`release`（`tag_name`、`is_draft`、`is_prerelease`、`asset`、`asset_sha256` 或 `null`）、`target`（本机 Rust 目标三元组）与 `reasons` 字符串数组。仅当仓库名为合法 `ifg-<name>`、最新 Release 已发布且恰有一个匹配本机目标并记录 SHA-256 的资产时为 `compatible`，其余为 `candidate`。`--limit` 默认 30、范围 1-100；`--page` 对候选流分页（从 1 开始）；`-R OWNER/REPO` 只检查该仓库且不能与查询同用，`--owner` 限定组织/用户。只读，不安装也不运行任何扩展；`/search` 404 或 HTML 回退明确报错，不冒充空列表。 |
| `extension browse` | 对象 `{url, opened}`：`url` 为 IronForge Web 搜索地址（带查询/`--owner`），`-R OWNER/REPO` 时为该仓库的 releases 页面；`opened` 表示是否已交给浏览器启动器（`--no-browser` 时为 `false`）。只读；`-R` 不能与查询同用。 |
| `skill search` | 注册表条目数组，按服务端顺序跨页合并到 `--limit`（默认 20、范围 1-100），每项保留服务端字段（`owner`、`repo`、`name`、`description`、`latest_version`、`content_digest`、`archive_digest`、`source_verified`、`publisher`、`updated_at`、`origin` 等），并增加客户端字段 `installed`（未安装为 `null`，已安装为 `{version, content_digest, path, error}`）。`--owner` 或 `-R OWNER/REPO` 发送 `owner`/`repo` 参数；响应带对应的 `applied_filters` 才视为服务端已过滤，旧服务端忽略参数时在 stderr 告警并在全部分页上本地过滤。受限 PAT 使用全局发现返回 403（退出码 4），旧服务端 404/HTML 回退报错而不冒充空结果。 |
| `skill list` | 默认（或 `--installed`）返回本地登记表数组，每项含 `name`、`version`、`owner`、`repo`、`source`、`content_digest`、`archive_digest`、`commit`、`git_ref`、`source_path`、`path`、`installed_at` 与 `error`（目录缺失/异常时为原因，否则 `null`）；读取本地登记表，不访问网络。`--registry` 返回目标仓库 `GET …/skills` 的 `skills` 数组（服务端字段原样），每项增加 `repository` 与 `installed`（同上）。 |
| `skill preview` | 对象含 `repository`、`owner`、`repo`、`skill`、`version`、`installed`、`detail`（`GET …/skills/{skill}` 的版本列表响应原样）、`manifest`（服务端版本清单原样）与 `skill_md`（服务端 `content` 响应原样）。只读：不下载归档、不安装、不执行；文本作为数据展示。 |
| `skill install` | 对象含 `name`、`version`、`owner`、`repo`、`source`、`path`、`content_digest`、`archive_digest`、`commit`、`git_ref`、`source_path`、`already_installed` 与 `replaced`（替换的旧版本或 `null`）；同源同版本同摘要已存在且未 `--force` 时 `already_installed` 为 `true` 且不写入。安装前按约束解析精确版本并校验清单、来源、提交、摘要响应头与解压内容摘要及文件列表，拒绝缺失摘要、越界路径、链接、设备文件、重复或大小写冲突条目、超限归档与损坏归档；在隔离目录验证后在锁内原子切换，失败保留旧版本。目标根为 `<config>/skills` 或 `--dir`，已存在但未登记的目录永不覆盖，也不写入其他 Agent 的全局技能目录。 |
| `skill update` | 数组，每项含 `name`、`ok`、`action`（`updated`/`current`/`failed`）、`dry_run`、`from_version`、`owner`、`repo`；当前或成功更新项含 `to_version`，成功更新另含 `path`、`content_digest`、`archive_digest`、`commit`；失败项含 `error`（与失败错误对象相同字段）。`--dry-run` 只调用 resolve，不下载也不写入；部分失败仍输出完整数组并返回非零，stderr 输出错误对象，失败项保留旧版本。`--version`/`--constraint` 指定精确版本或范围（可用于回滚）；未列名称等价全部。 |
| `skill remove` | 对象 `{name, removed, path}`；交互取消时 `removed:false` 且退出码 0。仅删除登记表内且为普通目录的目标；未登记的同名目录拒绝删除；`--no-input` 且无 `--yes` 退出码 2；未安装返回退出码 8。 |
| `skill publish` | `POST …/skills/publish` 的 `PublishOutcome` 原样（`name`、`version`、`content_digest`、`archive_digest`、`commit`、`existing`、`package_id`、`version_id`）。首次发布为 HTTP 201 `existing:false`；相同版本相同内容的重复请求为 HTTP 200 `existing:true` 且成功；同版本不同内容返回 409 `VERSION_IMMUTABLE`（冲突错误，退出码 1，保留 `error.reason`）；无写权限 403（退出码 4）。服务端从 Git ref 的树构建，不上传工作目录，也不创建 Release 或标签（与 `gh skill publish` 不同）；不接受 `--idempotency-key`。 |
| `schema` | 命令树描述对象，见下节。本地生成，不访问网络，不读取配置或令牌。 |

## 批次交接报告

`collab resume` 和 `collab verify` 默认在 stdout 输出一个 `ifg.collab.report/1` 对象，显式 `--json` 等价。报告的 `observed_at` 为 UTC RFC 3339 时间。字段和原因码可在同一主版本中追加。

- `batch_id`、`revision` 与 `stage` 标识批次和适用阶段。`scope.kind` 为 `batch`、`subset` 或 `discovery`。`scope.selected` 指选定项，`scope.added_dependencies` 指按依赖纳入的项。
- `verdict` 为 `ready`、`blocked`、`stale` 或 `unknown`。`complete` 说明所需事实是否完整。`counts` 独立记录必需数、定位数、完整数、各主状态计数及可选数。发现模式的批次 ID、修订、阶段和批次计数为 `null`，`counts.located` 记录可见数，`scope.known` 与 `complete` 均为 `false`。
- `items` 包含稳定 ID、声明状态、实际判定、已采纳的检查来源与证据 ID、原因和后续动作。批次项可含完整 Git 对象 ID 及依赖根因。组发现项的 ID 是链接 ID，已有任务另通过 `task_id` 标识。任务发现项的 `completion` 分开列出默认和自定义条件，`dependencies` 保存服务端声明，`work_packages` 列出可见工作包及版本。权限、分页和其他可恢复问题见 `reasons[].code` 与 `section`。
- `resume` 生成报告即返回 0。`verify` 仅在 `complete: true` 且 `verdict: "ready"` 时返回 0，其他有效报告返回 1。无报告的错误保持 stdout 为空，JSON 模式在 stderr 最后一行输出错误对象。脚本应同时判断退出码和报告结论。
- `--summary` 输出人读摘要并与 `--json` 互斥。这两个入口拒绝模板、字段投影、jq 和 JSONL。参见 [批次交接指南](collab-batch.md)。

## 协作发现与任务查询

以下四个只读命令默认输出单个 JSON 对象，支持显式 `--json` 或互斥的 `--summary`。它们拒绝 `--session-file`、模板、字段投影、jq 与 JSONL。失败且没有可用报告时，stdout 为空，stderr 末行是结构化错误。取得部分本地清单时，仍从 stdout 读取报告并检查退出码。

- [本机批次列表](collab-discovery.md) 的 `items` 使用相对目录名。检查 `scan_complete`、`issues` 和各条目的 `conflict`，不要按标题自动选择。
- `collab group list` 只返回锚仓一页摘要，保留 `as_of` 和 `next_cursor`。旧服务端缺少 `group_list` 时可按已知 ID 恢复。`resume --group` 的 `discovery` 区分 `visible_link_count`、`unique_task_count`、`commit_only_link_count`，不能据此推断完整交付范围。
- [任务查询](collab-context.md) 的 `task context` 默认预算 16384 字节。检查各分区的省略和截断标记。`task overlaps` 只提供声明的重叠提示，`authority` 为 `hint`。

## 本机批次操作

`collab batch` 的命令默认输出一个 JSON 对象，`--summary` 仅供人读。它们不接受 `--session-file`、`--host`、`-R` 或输出过滤参数。支持写入的命令在 schema 中标为 `write`，即便该命令默认只预览。自动化应核对退出码和报告内容。

| 命令 | 脚本应核对的字段 |
| --- | --- |
| [init 和 prepare](collab-prepare.md) | `init` 创建新规格。`prepare` 预览返回 `plan_digest`，确认后原样传给 `--apply`。核对 `writes_performed` 和各工作树的观察结果。 |
| [check 和 submit](collab-checks.md) | 选测预览看 `impact.suggestions`、`impact.uncovered_paths` 与 `impact.declared_checks`。执行使用已声明的检查 ID，核对是否实际通过。把 `run_id` 传给 `submit`，保留 `attempt_id`。 |
| review | 认可和撤销使用本次预览的 `review_digest`。交付文件的 `delivery_digest` 有独立用途。每个交付项分别认可。 |
| [preflight](collab-preflight.md) | 分仓核对 `pairs`、`ordered_steps` 与 `issues`。早期报告可以包含冲突并返回 0，严格模式在技术预检未通过时返回 1。预检不替代 `collab verify` 的交付判断或组合测试。 |

### 平台派工和集成跟踪

以下命令都在 `ifg collab batch` 下。将 `--batch DIR` 放在 `resources`、`runs` 的动作名之前。默认查询不写入记录。

| 命令 | 自动化使用约定 |
|---|---|
| [dispatch](collab-dispatch.md) | 预览检查 `status` 与 `plan_digest`。按摘要显式派工，逐项核对 `actions`。需要更新任务绑定时，使用单独的 `--publish` 写入本机清单的新修订。 |
| [resources](collab-resources.md) | 默认读取已有快照。显式 `collect` 后按 `conflicts`、`recommendation` 与 `suggested_parallel_builds` 安排并发，未知容量不能作零处理。 |
| [runs](collab-resources.md) | `collect` 未通过或证据不完整时退出 1 并保留报告。检查 `run_id`、`outcome`、`source`、候选、步骤和构建身份。`show` 与 `import` 成功仅表示读取或导入成功。 |
| [integration](collab-integration.md) | 依据 `first_incomplete`、`stages` 和 `can_continue` 恢复工作。离线观察保留时点，显式启用在线来源才能核对当前 PR。查询未就绪时使用 `--strict` 获得退出码 1。 |

## `ifg schema` 文档

`ifg schema [COMMAND...]` 从 clap 定义在运行时生成一个 JSON 对象，供 agent 发现命令。不带参数时列出全部命令；给出命令路径（如 `ifg schema pr merge`）时，`commands` 只含该子树。未知路径返回用法错误（退出码 2）。

顶层字段：

- `schema_version`：整数，当前为 `1`。
- `ifg_version`：字符串，生成本文档的 ifg 版本。
- `commands`：数组，每项为一个命令（子树根或全部顶层命令）。
- `global_args`：根命令的全局参数（如 `--host`、`--json`），各命令不重复列出。
- `exit_codes`：对象，键为退出码字符串（`"0"`、`"1"`、`"2"`、`"4"`、`"8"`），值为含义说明。

命令对象字段：

- `path`：字符串数组，从顶层到该命令的名字，例如 `["pr", "merge"]`。
- `about`：字符串或 `null`，简短描述。
- `args`：参数数组。每项含 `name`、`long`（如 `"--merge"`，无则 `null`）、`short`（如 `"-R"`，无则 `null`）、`positional`、`required`、`takes_value`、`multiple`（布尔）、`possible_values`（字符串数组或 `null`）、`help`（字符串或 `null`）。
- `subcommands`：子命令对象数组；叶子命令为 `[]`。
- `json_supported`：叶子命令为布尔值，表示是否接受 `--json` / `--template`（`view` 命令加 `--web` 时不接受，该限制未在此表示）；非叶子命令为 `null`。`events watch` 仅支持流式 `--jsonl`，因此该字段为 `false`。`collab resume`、`collab verify`、`collab batch` 的子命令及上述协作查询的此字段为 `true`，只支持单份 JSON 报告，不支持模板。
- `fields_supported`、`jq_supported`、`jsonl_supported`（1.x 新增）：叶子命令为布尔值，表示是否接受对应的全局结构化输出选项；非叶子命令为 `null`。`events watch` 的 `jsonl_supported` 与 `fields_supported` 为 `true`，`jq_supported` 为 `false`。
- `effect`：叶子命令为 `"read"`、`"write"` 或 `"destructive"`；非叶子命令为 `null`。`api` 固定为 `write`，因为其 HTTP 方法在运行时决定。
- `accepts_idempotency_key`：叶子命令为布尔值，表示是否接受全局参数 `--idempotency-key`（见 README 的“幂等写入”一节）；非叶子命令为 `null`。取值来自 `cmd::IDEMPOTENT_WRITES` 表，该表只列出一次请求、且路由受服务端支持的写命令。

兼容规则：1.x 内可以新增字段和新的枚举值（例如新的 `effect` 取值），但不删除或改变已列出字段的类型与含义。`accepts_idempotency_key` 即为 1.x 内新增的字段，旧版本的使用方应忽略它。使用方应忽略不认识的字段；遇到不认识的 `effect` 值按 `write` 处理，不把它当作只读。`json_supported` 与 `effect` 的依据分别是 `cmd::STRUCTURED_OUTPUT` 表和 `cmd/schema.rs` 中的副作用列表，新增命令时须同步更新，未列出的叶子命令默认为 `read`。`accepts_idempotency_key` 的依据是 `cmd::IDEMPOTENT_WRITES`，同样须与命令同步更新。

其他客户端构造的结果按当前命令语义使用；不把它们误认为单个服务端响应。模板输出不是 JSON 契约的一部分。

## 结构化输出修饰选项（`--fields`、`--jq`、`--jsonl`）

以下选项是全局参数，支持情况由 `ifg schema` 的对应字段标明；其他命令在发起任何请求或本地副作用之前以退出码 2 拒绝。`events watch` 是流式特例，只接受 `--jsonl`（以及与之搭配的 `--fields`）。

| 选项 | 行为 | 与其它选项的关系 |
| --- | --- | --- |
| `--json` | 保持原有行为：一个完整 JSON 值（数组或对象），不改变服务端原字段。 | 与 `--template`、`--jsonl` 互斥。 |
| `--fields A,B` | 把输出投影到指定字段（逗号分隔、去重保序）。支持嵌套点分路径（如 `user.login`、`user.meta.team`、`items.0.name`），按路径构建嵌套对象/数组；对象输出投影为一个对象；数组输出逐项投影其中对象元素，非对象元素原样保留；缺失路径输出 `null`（中间路径缺失时同样补出嵌套结构）。可单独使用（隐含 `--json`），也可与 `--json`、`--jsonl`、`--jq` 搭配。空段名、空字段名、含空白/控制字符的字段名在请求前以退出码 2 拒绝。 | 不与 `--template` 同用。 |
| `--list-fields`、`--fields ?` | 字段发现：把输出文档替换为可用的点分字段路径 JSON 数组（数组响应按每个对象元素的相对路径合并；空对象/空数组保留其路径），随后按常规渲染器输出（可配 `--jsonl` 每行一个 JSON 字符串路径，或 `--jq`）。不能与 `--fields`、`--template` 或 `--strict-fields` 同用；`events watch` 流式命令拒绝。 | 隐含结构化输出；路径发现不修改服务端数据。 |
| `--strict-fields` | 与 `--fields` 一起使用：任何请求的路径在响应中缺失时在写出 stdout 之前以退出码 1 失败（stderr 输出错误对象），stdout 为空；空数组不视为缺失。不能与字段发现或 `--template` 同用。 | 需要 `--fields`（非 `?`）；写请求已成功后响应字段缺失时仍需核对服务端状态。 |
| `--items` | `search`、`search repos|issues|prs|wiki` 列表及指定 `--scope-repo` 或 `--owner` 的 `search code|commits`：对合并并截断后的 `results` 数组应用结构化渲染，使 `--fields`/`--jq`/`--jsonl` 逐条投影与输出。其他命令和未指定跨仓范围的 `search code|commits` 在请求前以退出码 2 拒绝。 | 与 `--template` 互斥；可与 `--json`、`--fields`、`--jq`、`--jsonl` 搭配。 |
| `--jsonl` | 数组逐项输出一行紧凑 JSON（空数组输出 0 字节）；对象输出一行。可配 `--fields`。 | 与 `--json`、`--jq`、`--template` 互斥。 |
| `--jq EXPR` | 把与 `--json` 相同的 JSON 文档（应用 `--fields` 之后）经 stdin 交给系统 `jq -M -- EXPR`；stdout/stderr 由 jq 继承。表达式为空、jq 不存在或 jq 退出非零时命令返回非零（退出码 1），并保留已有错误对象约定。`api` 的 `--jq`/`--jq-raw` 保持原有原始响应与 GET 限制。 | 与 `--template`、`--jsonl` 互斥；可配 `--json`、`--fields`。 |
| `-q/--template` | 保持原有行为，不参与字段投影、jq 或 JSONL。 | 与 `--json`、`--fields`、`--jq`、`--jsonl` 互斥。 |

输出失败时：BrokenPipe（消费者提前关闭管道）视为正常结束；其他写 stdout 失败返回非零（退出码 1），并在使用 `--json`/`--fields`/`--jq`/`--jsonl` 时于 stderr 追加单行错误对象。写入命令先完成服务端请求再输出；请求失败时 stdout 不写出任何部分成功结果，stderr 保持普通提示与（机器输出模式下）错误对象，退出码沿用 0/1/2/4/8。`--template` 失败时仍不输出错误对象。

组合使用 `--fields` 和 `--jq` 时，包含 `api` 在内的命令先投影再执行过滤器。带 `--jq` 的写操作会先检查 jq 是否可启动并编译表达式。过滤器仍可能因实际数据而执行失败，遇到这种情况请先核对服务端状态，避免重复写入。

`search` 使用新增条件（`no_assignee`、`no_label`、`review_requested`、`checks`、`milestone`、`mentions`、`participant`、`archived`、`owner`）时，客户端在每一页核对服务端的 `applied_filters`，避免旧实例忽略参数后返回错误结果。Issue、PR 和混合检索使用 `--visibility` 或 `--language` 时分别确认 `visibility` 或 `repo_language`，并在输出前复核各页。提交搜索的精确过滤分别确认 `hash`、`tree`、`author_name`、`committer_name` 和 `committer_email`。输出形状沿用上表。

## 失败时的错误对象

带 `--json` 的命令失败时，stderr 的最后一行是一个单行 JSON 对象；stdout 从不写入它。该行之前是普通的 `ifg: ...` 提示；服务端给出 `hint` 时，提示之后还会多一行 `hint: ...`。无 `--json` 时只有普通提示（以及可能出现的 `hint:` 行），不输出 JSON。

```json
{"error":{"kind":"conflict","http_status":409,"reason":"branch_exists","hint":"choose another name","message":"API error (HTTP 409): branch already exists","retryable":false}}
```

| 字段 | 类型 | 含义 |
| --- | --- | --- |
| `kind` | 字符串 | 固定词表：`usage`（命令行用法错误，含 clap 拒绝的参数）、`auth`（401/403 或本地无 token）、`not_found`（404 或本地未找到）、`conflict`（409）、`validation`（422）、`rate_limited`（429）、`server`（5xx）、`network`（连接、TLS、超时）、`other`（其余）。1.x 中可以新增取值；遇到不认识的取值按 `other` 处理。 |
| `http_status` | 整数或 `null` | 服务端 HTTP 状态码；没有 HTTP 响应（网络失败、本地用法错误）时为 `null`。 |
| `reason` | 字符串或 `null` | 服务端 `error.reason`，去除控制字符后原样输出；缺失时为 `null`。ifg 不把它映射为其他文本。 |
| `hint` | 字符串或 `null` | 服务端 `error.hint`，处理同 `reason`。 |
| `message` | 字符串 | 与 `ifg:` 提示行相同的文本，不含 `ifg: ` 前缀。 |
| `retryable` | 布尔 | 仅网络失败、429 和 5xx 为 `true`。ifg 只会重试带幂等键的写请求（见 README）；该字段只表示此类错误值得由调用方重试。 |

错误对象不含服务端的 `details`，本版本也不输出它。退出码仍为 0/1/2/4/8，与是否带 `--json` 无关。`ifg api` 不带 `--json` 时的原始响应字节不受影响。

## 验证

`bash scripts/check.sh` 包含格式、Clippy、手册和工作区测试。重点回归位于 `crates/ifg/tests/`：`cli.rs`（PR 评论聚合）、`issue_view_comments.rs`、`release_create.rs`、`release_view_json.rs`、`search_raw.rs`、`status.rs`、`notifications.rs`、`api_raw.rs`、`api_ext_headers.rs`、`api_ext_fields.rs`、`api_ext_paginate.rs`、`api_ext_cache.rs`、`output_errors.rs`、`structured_commands.rs` 和 `error_json.rs`（失败时的错误对象）。这些本地模拟测试验证 ifg 的转换；`p1_dashboard_output.rs` 覆盖跨仓查询、结构化输出与事件监听，`p1_issue_collab.rs` 覆盖 Issue 协作、附件与标签克隆，`p1_issue_search.rs` 覆盖 `@me` 身份、Issue 关系/模板/附件、搜索条件、`--items`/嵌套字段/字段发现/严格校验与旧服务端检测，`p1_repo_ops.rs` 覆盖分支/标签写操作、提交 diff/签名、星标/关注、转移、主题、镜像与 autolink，`p2_repo_policy.rs` 覆盖部署密钥、分支/标签保护与只读预检；`p1_pr_workflow.rs` 覆盖 PR 编辑、标签/指派、评论归属、筛选分页、绑定预期 SHA 与回退；OpenAPI 快照测试仅检查登记的路径和部分字段，不能证明所有服务端版本兼容。发布验收还须按发布清单检查指定服务端和真实环境。
