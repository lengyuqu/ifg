# 修改发布目标与清理标签

```sh
ifg release edit v1.2.0 --target refs/heads/release/1.2
ifg release edit v1.2.0 --target "$COMMIT_SHA" --draft=false --latest
ifg release delete v1.2.0 --cleanup-tag --yes --json
```

`release edit --target` 接受分支名、完整分支引用或从仓库分支或标签可达的完整提交 ID。它固定解析出的提交，并在写入时核对分支、发布和 Git 标签。只有草稿可更换目标。已有 Git 标签时，只能选该标签指向的提交，历史草稿也可按此修正。已有发布者签名或构建来源记录的发布拒绝换目标。需要使用不同提交时，另建草稿和标签。

`release delete` 默认保留 Git 标签。显式加 `--cleanup-tag` 时，确认会显示受影响的发布及标签对象，未带 `--yes` 的非交互调用退出 2。服务端核对保护规则、共享引用和现有证明，先提交发布删除，再按原始对象 ID 条件清理标签。有证明、保护拒绝或确认对象变化时，清理请求可在发布删除前失败。附注标签使用标签对象 ID。

带 `--cleanup-tag` 时，`--json`、`--jsonl` 和 `--fields` 可读取 `release_deleted`、`tag_status` 及 `expected_tag_object_sha`。标签阶段成功或原本缺失退出 0。若发布已删但清理标签时失去权限，退出 4。其他标签阶段失败退出 1。响应一并包含恢复建议。收到部分成功或网络结果未知时，先读发布 ID 和 Git 标签现值。需要继续清理时，确认权限和原始对象 ID 后，单独调用带 `expected_sha` 的 IronForge 标签删除接口。使用相同幂等键重放同一 HTTP 写入可取回服务端已保存的结果。

两项选项要求配套 IronForge 在仓库详情声明 `supports_release_ref_changes`。旧服务端在发送写入前会被识别并提示升级。普通发布编辑和删除沿用既有接口。

## 隔离联调

本组 E2E 入口为 `p2_release_targets`。给共享脚本接入 `--release-targets` 时，使用本组编译的 CLI、从干净服务端提交构建的镜像、随机回环端口、独立临时卷和可注册测试用户的空数据库。用例生成自己的临时用户和 PAT，并核对服务端的 `build_commit` 与 `build_dirty=false`。

```sh
unset IFG_E2E_PAT
: "${IFG_E2E_URL:?set the isolated loopback URL}"
: "${IFG_E2E_BUILD_COMMIT:?set the full server commit}"
: "${CARGO_BIN_EXE_ifg:?set the absolute path to the built ifg binary}"
export IFG_E2E_URL IFG_E2E_BUILD_COMMIT CARGO_BIN_EXE_ifg
cargo test --locked -p ifg-e2e --test p2_release_targets -- --ignored --nocapture --test-threads=1
```
