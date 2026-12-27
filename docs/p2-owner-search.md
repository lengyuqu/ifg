# 按所有者检索代码和提交

```sh
ifg search code "error handling" --owner platform --extension rs --limit 20 --json
ifg search commits "fix" --owner platform --ref main --order asc --limit 25 --page 2 --json
ifg search code "retry" --owner alice --items --fields repository,file_path --jsonl
```

`--owner` 接受一个 IronForge 用户名或组织名，使用服务器上的名称。它与 `-R` 和 `--scope-repo` 互斥。提交查询的 `repo:`、`repository:`、`owner:` 和 `org:` 也与 `--owner` 互斥。代码查询仍是字面量，其文件筛选通过原有参数指定。

仓库枚举使用现有按所有者筛选的仓库搜索，包含当前身份可读的私仓和协作者可读的仓库。枚举有多页时校验每页的范围、标识和条数。最多搜索 128 个可读仓库，超过时命令要求使用 `--scope-repo` 指定目标。受仓库允许列表限制的 PAT 请使用 `--scope-repo`。同名文件在不同仓库中分别列出。同一 SHA 在不同仓库中分别列出，每仓每条身份只出现一次。

每仓在查询时读取 Git。代码使用不区分大小写的字面量匹配，提交使用指定 ref 的可达历史。默认查询各仓的默认分支。服务端确认 HEAD 尚未指向提交且仓库没有任何 Git 引用时，默认 ref 搜索中该仓贡献零命中。显式 ref 无法解析、非空仓缺失默认 ref 或无法确认空仓状态时整次失败。旧服务端如能确认限定范围和权限保护，可以搜索普通仓库。空仓跳过功能需要支持 `allow_empty` 的服务端。

代码按仓库名、文件路径排序，提交按作者时间排序，同一时间按仓库名、SHA 升序排列。先合并排序，再应用分页。默认 `--limit 30`，每页最多 100 条。`--page × --limit` 必须不超过 100。每仓返回足以计算所请求全局页的排序前缀；`total` 是完整匹配计数，可大于可访问的前 100 条。提交历史达到遍历上限或无法完整读取、请求超时、响应不一致或范围变更会使命令以非零退出且不输出部分结果。成功的 `--json` 保留 `results`、`total`、`page`、`per_page` 与 `truncated: false`。`--items` 可与字段选择、`--jq` 和 `--jsonl` 等数组输出方式搭配。

命令整体限时 60 秒，串行执行。枚举最多两页，查询前后各执行一次。每仓在读取前后核对权限和仓库 ID，服务端单仓 Git 查询也在仓库生命周期锁内鉴权和复查。每个响应最多 2 MiB，代码和提交沿用[单仓 Git 扫描预算](p1-search-output.md)。命令只缓存请求页所需的结果。多个仓库的 Git 引用和权限可能在请求之间变化，前后复查不构成原子权限或 Git 快照。
