# CI Secret 与 Variable 的组织和环境范围

新增范围使用具备 `supports_ci_scopes: true` 能力的 IronForge。ifg 从目标组织或仓库详情确认能力，再发送组织配置、环境 Secret 或有效来源诊断请求。仓库 Secret 和现有的仓库及环境 Variable 仍走原接口。

## 设置和删除

组织命令可在 Git 工作区外执行。使用 `--host` 或现有的主机配置选择实例。组织命令用 `--org`，仓库命令用 `-R OWNER/REPO` 或当前仓库，`--environment` 在目标仓库内选择环境。`--org` 与 `-R`、`--environment` 互斥。

```sh
ifg variable set BUILD_MODE release --org example --visibility all
ifg variable get BUILD_MODE --org example --json
ifg variable list --org example --jsonl
ifg secret set REGISTRY_TOKEN --org example --visibility private --stdin < ./registry-token
ifg secret import --org example --visibility selected --repository-id 42 --file ./ci.env
ifg secret list --org example --json
ifg secret delete REGISTRY_TOKEN --org example --no-input --yes

ifg -R example/service ci environment create staging --protected
ifg -R example/service secret set DEPLOY_TOKEN --environment staging --stdin < ./deploy-token
ifg -R example/service secret list --environment staging --json
ifg -R example/service variable set DEPLOY_MODE preview --environment staging
ifg -R example/service variable effective --environment staging --jsonl
ifg -R example/service secret delete DEPLOY_TOKEN --environment staging --no-input --yes
```

每次组织写入都须显式设置 `--visibility`。省略范围会得到用法错误。

| 范围 | 有效仓库 |
| --- | --- |
| `all` | 该组织的公开和私有仓库 |
| `private` | 该组织中当前为私有的仓库 |
| `selected` | 由一个或多个 `--repository-id` 指定的同组织仓库，重复 ID 会去重 |

可用 `ifg -R example/service repo view --jq .id` 查看稳定仓库 ID。选定范围至少需要一个仓库 ID，其他范围不可携带仓库 ID。每次 `set` 替换值及其范围。删除须明确确认，在非交互环境中使用 `--no-input --yes`。

## 管理权限和运行时来源

组织范围的管理需要组织管理员。环境 Secret 和仓库 Secret 需要仓库管理员。环境 Secret 附着于真实环境，其他仓库中同名的环境是独立对象。Secret 结果只含元数据。Variable 的管理读接口显示普通变量值。

`variable effective` 用于检查配置层级和遮蔽，按调用者权限显示名称、类型和层级。作业分派时使用实时仓库和环境状态。在每种类型内，符合条件的环境配置覆盖仓库配置，仓库配置覆盖组织配置。Secret 最后覆盖同名 Variable。诊断的环境选项用于选择对照范围，任务仍须经过正常的环境审批和执行门禁。

Secret 从文件、标准输入或隐藏终端提示读取。`secret set --file FILE` 可省略 NAME，此时按 dotenv 批量导入，等价于 `secret import --file FILE`。导入在写入前校验整份文件。每个名字独立返回结果。部分成功时，按失败名称重试并使用原目标和仓库范围。若遇到网络中断，可对不确定的名称使用相同配置重新执行 `set`。JSON 摘要提供 `complete`、`partial`、`succeeded` 和 `failed`。

组合或输入错误退出 2，认证或权限问题退出 4，资源不存在或服务端能力缺失退出 8。批量导入有失败条目时退出 1。

## 隔离联调

分别使用内置执行和外部 Runner 的独立实例。外部模式须在执行前连接隔离的 `ironforge-runner`。测试实例和 Runner 容器都使用临时凭据、独立网络和数据卷。仅服务端发布回环端口。Runner 的 shell 步骤在临时容器内运行，容器不挂载宿主工作区或 Docker 套接字。服务端候选镜像从干净提交的 `git archive` 构建，构建参数见 [E2E 自托管 runner](ci-e2e-runner.md)。

```sh
cargo build --locked -p ifg
export CARGO_BIN_EXE_ifg="$PWD/target/debug/ifg"
export IFG_E2E_URL="http://127.0.0.1:$scope_test_port"
export IFG_E2E_BUILD_COMMIT="$scope_server_sha"
unset IFG_E2E_PAT IRONFORGE_PAT IRONFORGE_URL
cargo test --locked -p ifg-e2e --test p2_ci_scopes -- --ignored --nocapture --test-threads=1
```

测试会核对干净构建标记和完整提交 SHA，用临时账号、组织和公开及私有仓库触发真正的流水线。验证以作业内断言及遮蔽后的日志为准。设置 `IFG_E2E_SCOPES_CONTAINER` 可启用重启专项。外部模式另可设置 `IFG_E2E_SCOPES_RUNNER`，用于验证作业排队期间撤回审批资格。两个容器须带 `ifg-p2-scopes=disposable` 标签，且名称分别以 `ifg-p2-b-server-` 和 `ifg-p2-b-runner-` 开头。建议主控将该专项接入 `--ci-scopes`，以同一提交和镜像记录两种执行模式的结果。
