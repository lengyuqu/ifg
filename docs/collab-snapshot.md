# 协作批次快照和交接

从已确认的批次目录保存比较基准。后续终端可以读取同一份基准。快照只在显式指定的文件发布，目标存在时返回错误。

```sh
ifg collab batch snapshot --batch BATCH --offline --out /path/before.json
ifg collab resume --batch BATCH --offline --compact --since /path/before.json --for-group A
ifg collab batch integration --batch BATCH --offline --compact --since /path/before.json
```

快照包含整个本地批次的清单身份、修订及关联的上一修订、读取时点、交付和候选提交、集成阶段、证据引用及来源。它使用独立的 `ifg.collab.snapshot/1` 格式和记录摘要。将文件放在已有目录下。移动该文件不会改变其比较范围。快照包含内部标识及 Git 对象 ID，按本地资料管理。

`comparison` 显示前后身份和范围。条目中 `kind: "change"` 标明交付、检查、仓库或集成阶段。交付通过本地 ID 和仓库身份匹配。负责人变化保留原交付的 ID，提交、检查定义和证据引用变化会标记需要核对的条目。允许同一清单的两次观察，或声明前序修订且有共同仓库身份的相邻修订。跨批、跳过修订、同修订清单改写和仓库身份冲突时，比较栏并列显示两次观察的身份。

`deleted` 表示完整的当前清单已移除该交付或仓库标识。清单中明确的替代和撤回显示为 `replaced`、`cancelled` 或 `withdrawn`。`source_missing`、`unreadable` 和 `not_queried` 表示相应记录的读取状态。清单的移除与平台任务的存在性各由独立来源判断。离线快照只保存本地最小状态，平台交接、问题、决定和会话从当前可读来源获取。

变更条目、交付和集成阶段共用 8192 字节分页。用同一命令、范围及基准文件继续传入 `--cursor CURSOR`。基准内容、选择范围或相关事实变化后，重新读取第一页。

## 按组查看当前交接

```sh
ifg collab resume --batch BATCH --offline --compact --for-group A
ifg collab resume --batch BATCH --compact --for-group A --ironforge
```

`--for-group` 使用本地清单分组并纳入前置项。组视图会列出无平台映射或本地缺失的依赖，以及声明路径同已绑定工作树实际 Git 变化的差异。路径覆盖声明按字面文件或目录前缀解释。路径来源不完整时显示原因。每项路径详情最多列出 256 条，`omitted_count` 包括超出上限及不能安全展示的路径。

`--ironforge` 显式读取匹配且已认证的 IronForge 仓库，普通 Git 仍可离线恢复。本地 `owner_label`、平台当前 `owner`、`platform_handoff` 和接管历史各有独立含义。短时离线时，`claim: "coordinate_with_owner"` 表示先联络负责人。`may_request` 表示任务状态和生命周期允许向有权者提出申请，实际申请仍由平台验证。已完成任务标记为 `closed`。

`handoff_section` 显示问题、决定和接管历史的读取状态。每项从平台读取至多十条，`partial` 表示仍有后续记录。已接受交接按已读记录的接受时间选择，有续页时不能证明它是整个历史中最新的一条。打开问题、有效决定及符合当前负责人的接管记录以 `handoff_record` 展示标识和状态。端点未部署、访问失败和离线都会保留显式来源状态。项目标题、问题正文、决定理由及交接中的用户正文均不进入快照或摘要。

详情可用现有的 `collab handoff list TASK_ID`、`collab question list TASK_ID` 和 `collab decision list TASK_ID`，按已授权仓库和对应命令提示继续读取。
