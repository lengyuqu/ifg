# 读取协作批次接手摘要

先列出记录根目录中的批次，再选择要检查的目录。同一根目录可能包含相近名称或不同修订的批次。

```sh
ifg collab batch list --root ROOT --summary
ifg collab resume --batch BATCH --offline --compact
ifg collab resume --batch BATCH --offline --compact --for-group B
ifg collab batch integration --batch BATCH --offline --compact
```

## 查看交付范围和负责人

`resume` 默认检查组合阶段。用 `--stage handoff` 查看当前交付阶段，或重复使用 `--item ID` 选定交付。用 `--for-group ID` 按本地清单组筛选，`entries` 以 `scope: "prerequisite"` 标记自动纳入的前置项。选定组或交付时，`counts` 对应该范围及其前置项，`batch_counts` 展示清单统计并标记全批未评估。分支数按仓库和分支计，多个交付可共用一条分支。

每个交付条目可显示候选完整 OID、正式判定、依赖、证据引用和下一步。`owner_label` 来自本地清单。`owner` 只有当前可读取的 IronForge 任务明确报告会话时才显示负责人，否则标记未核实或已观察到未分配。平台声明、完成条件、本地检查及交付阶段分别显示。

用 `resume --batch BATCH --compact --ironforge` 读取当前可见的 IronForge 交接状态。摘要最多检查每项交接列表的前十条，分页未尽时会标记结果可能不完整。成功读取的已接受交接状态和当前负责人各有自己的来源。需要读取完整列表时用 `ifg -R OWNER/REPO collab handoff list TASK_ID`。

## 恢复集成进度

从 `first_incomplete` 查看正式集成顺序中第一个未完成必需阶段。阶段行包括可信来源、结果、原因和下一步，可用时带候选、运行、PR 或基线引用。同步和冒烟在当前合并得到验证后才有可操作依据。没有要求 CI 时，`CI_NOT_QUERIED` 是可选信息。资源栏显示可取得的历史快照及采集时点。

离线读取已绑定 PR 仍会列出其编号和已有历史观察。验证当前远端状态时重新执行命令并显式选用 `--github` 或 `--ironforge`。访问失败时报告当前信息不可用。需要运行细节时用 [完整集成报告](collab-integration.md) 或 [运行记录](collab-resources.md)。

## 翻页和退出码

`--compact` 每页输出一行 JSON，包含换行至多 8192 字节。`page.total` 和 `page.remaining` 统计整个 `entries` 序列中的记录数。交付详情较多时，`item_detail` 条目由 `item` 和 `section` 关联到交付。资源较多时随 `resources` 条目分页。保持原命令和范围参数不变，以 `--cursor CURSOR` 传入 `page.next_cursor` 继续读取。收到 `COMPACT_CURSOR_INVALID` 或 `COMPACT_OBSERVATION_CHANGED` 时，从第一页重新读取。

摘要与 `--summary`、输出过滤及模板互斥。集成摘要与记录候选、PR、运行、基线或观察的写入选项互斥。读取成功返回 0，使用 `integration --strict` 时有未完成必需阶段返回 1。自动化脚本应读取 `verdict` 和 `complete` 判断实际状态。
