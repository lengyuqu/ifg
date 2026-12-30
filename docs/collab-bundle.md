# 离线复核材料

`ifg collab batch audit` 可以从已有本地记录生成脱敏交接包。导出时用 `--item` 选择交付，可重复指定。包会带上实际复核需要的依赖闭包。省略 `--item` 会选择全批。目的目录的上一级应已存在，且路径各级应使用真实目录。每次导出使用新的目录名。若 macOS 临时目录经过 /var 或 /tmp 等符号链接，先在可信的父目录中用 `pwd -P` 核对实际路径，再使用该物理路径导出和读取。

```bash
ifg collab batch audit --batch ./batch --offline --item C2a --export ./bundle-c2a
ifg collab batch audit --from ./bundle-c2a --offline
ifg collab batch audit --from ./bundle-c2a --batch ./reviewer-batch --offline --strict
```

非 Windows 平台的原子发布目前使用 Linux 和 macOS 的不可替换目录重命名。导出先在目标文件系统内写完所有文件再发布，目的地已存在时命令报错。可以转移目录中的全部文件，保持名称和原始字节。格式为 `ifg.collab.audit-bundle/1`，单个包限 512 个文件、每文件 4 MiB、总计 16 MiB、16,384 条投影记录和 12 层 JSON。读入只接受索引规定的平面布局和固定 JSON 格式。

## 可传输的内容

- `manifest.json` 记录批次 ID、版本、源清单摘要、观察时点、交付范围、选中项与依赖、投影文件清单及各文件摘要。`deliveries.json` 保存交付、候选、基线和当时观察到的 Git OID。`findings.json` 保存检查、认可状态、缺口与引用。
- 共用的运行只存一份 `record-NNNN.json`，索引列出受影响的交付。迟到失败、适用的替代关联、人工认可和缺件仍在投影中。缺少投影时，核验报告列出路径、记录 ID 和受影响交付。导出时源记录已经缺失的情况在历史缺口中保留。
- 运行投影保留适用的固定检查选择、原件引用和摘要。组合运行还可携带已记录的锁文件、平台、构建镜像及二进制身份，供对比新运行输入。审批自由文本、审核人、机器路径、仓库 URL、原始日志、配置、平台正文和会话凭据都不随包传输。人工证据 ID 使用不透明的派生标识。

## 三项核验结论

- `internal_consistency` 校验包内文件、摘要、范围和关联。`consistent` 表示观察到的投影及引用自洽。`source_originals` 始终为 `not_included`。原摘要引用用于定位原件。投影摘要用于校验所带字节。校验和无法鉴定签发人或确认包外记录完整性。
- `local_site` 只在接收方显式给出可信的 `--batch DIR` 时对比现场。该目录使用接收方本机的 `local.json` 绑定实际仓库和工作树。报告保留旧、新 Git 观察，以及交付、认可、迟到反证和已绑定组合运行的对比。没有所需工作树或本机原件时，结论为 `unverified`。`platform.status` 为 `not_queried`，所以普通 Git、旧平台和不同权限下也能核对本地材料。
- `independent_rerun` 默认是 `not_provided`。接收方可自行运行固定目标，再用 `--rerun ID` 指向其可信本地批次中新生成的 `runs collect` 记录。可重复指定，必须同时给出 `--from` 和 `--batch`。命令验证记录封印、批次版本、新的完成时点、实际候选与树、检查选择、结果和输入指纹。已存在于包内的运行不能作为新证明。`passed_for_selection` 仅覆盖所列运行和选择，执行者身份的独立性仍为未验证。

```bash
ifg collab batch runs --batch ./reviewer-batch collect \
  --repo-id cli --checkout ./reviewer-checkout --candidate FULL_OID --kind docs --selection ifg
ifg collab batch audit --from ./bundle-c2a --batch ./reviewer-batch --offline --rerun RUN_ID
```

使用匹配的运行环境和输入。缺工作树、没有新的受控运行、组合候选不可核实、输入指纹不同，或新运行没有通过时，报告保留待核验状态。审计不会代为重跑、绑定、认可、修改原批次或查询网络。

标准输出为 JSON。成功生成报告返回 0。需要将缺口作为门禁时用 `--strict`，必需缺口或显式请求的核验未通过时返回 1。非法参数、结构、版本或索引返回 2。导出格式独立于原批次，原有 `audit --batch ... --offline`、`--compact` 和 `--cursor` 保留原来行为。使用已有记录复盘可参阅 [批次复盘](collab-recap.md)。
