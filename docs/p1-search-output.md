# P1 搜索与输出

`ifg search prs --assignee USER` 在服务端筛选包含该用户的 PR 指派列表；`@me` 在请求前解析为当前用户，身份查询失败时命令失败。`--no-assignee` 筛选指派列表为空的 PR，二者互斥。筛选在服务端计数和分页前执行，跨页结果不会因客户端过滤而遗漏。服务端响应以 `applied_filters` 中的 `pr_assignee` 或 `no_assignee` 确认应用了条件；未确认时 ifg 返回非零并要求升级服务端。

`--json` 保留原有搜索分页对象；显式 `--items` 时输出结果数组，`--jq` 输入随之改变。详细契约参见 [JSON 兼容契约](json-compatibility.md)。
