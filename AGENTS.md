# 仓库协作约定

- `github`（`lengyuqu/ifg`）是主仓库。日常开发、代码同步和 CI 均使用 GitHub（`.github/workflows/ci.yml` 在 push 到 `main` 和 pull request 时触发）。
- `cnb`（`lengyuqu/ifg`，https://cnb.cool/lengyuqu/ifg）是备份仓库，不作为日常主推送目标。旧的 CNB `zdzso/ifg` 与 git233 镜像仍失效，不要重新添加。
- 推送时先确认目标分支和提交，使用非强制推送；保留现有未提交改动。

## 并行构建与磁盘管理

- 主控在派工前、合并并同步本地 main 后各运行一次 `bash scripts/check.sh --storage`（旧工作树可直接运行 `cargoy doctor` 和 `cargoy gc --merged --sizes`）。按剩余空间和同类任务产物大小安排并发，空间不足时分批构建。每次改代码无需重复扫描。
- 子任务只为需要编译的仓库创建独立 `target/`，共享 sccache，关闭增量编译。不要为每组复制整份构建目录或共享可写的 `CARGO_TARGET_DIR`。复用已核对的镜像，记录额外的临时构建目录，交接证据放在 `target/` 外。
- 仅主控负责回收。预览还会列出过期、可能尚未合并的目录。获准清理后，逐项核对归属、已合并状态、未提交改动和在用进程，只回收本批已结束任务的构建产物。混有其他任务时禁止整批 `--apply`。保留工作树和共享缓存，用清理前后的可用空间差值核实效果。

## 本地测试分工

- 开发和并行子任务按变更影响选测。用 `bash scripts/check.sh -p ifg --test search_subcommands` 这样的命令限定测试目标。改客户端契约时测 `-p ifg-client --test contract`，跨端行为只跑相关隔离 E2E。纯文档只查内容、链接和差异。
- 分组提示词只要求相关回归，交接时列出提交、命令、实际通过数和未覆盖项。无参数的 `scripts/check.sh` 是全量检查，留到主控统一集成。
- 同一批改动收齐后，主控在最终候选上运行一次 `bash scripts/check.sh --full`。联动 IronForge 时先验服务端，固定基线后统一跑组合 E2E。失败先重跑失败用例和受影响范围，集中修复后再复验受影响的门禁。合并前后文件树和依赖一致时只做冒烟。

<!-- cargoy:managed:start -->
## Rust build workflow (cargoy)

- Prefer `cargoy check` over raw `cargo check` after editing `.rs` files: it returns compact root-cause diagnostics (span labels with expected/found, caret + continuation lines, fix suggestions, downstream cascades folded into the root cause) and hides warnings while errors remain. Subdirectory Cargo workspaces (e.g. `src-tauri/Cargo.toml`) are discovered automatically, or pass `--dir PATH`.
- Use `cargoy build`, `cargoy clippy --all-targets`, `cargoy test` (add `--no-run` for compile-only), or `cargoy nextest` for the same treatment. Pass `--timeout SECONDS` on long builds to flush partial diagnostics on timeout or interrupt, and `--include-warnings` only after errors reach 0. `cargoy check --format json` emits `schema: "cargoy.check/1"`.
- Trust the exit code and `ok` field: `FAIL` with `[cargo stderr]` means cargo itself failed (bad manifest, sccache wrapper refusal, build script) even when no compiler diagnostics were parsed.
- Run `cargoy doctor` to audit effective Cargo config (global vs project sccache/incremental conflicts, endpoint reachability, `[profile.dev]` bloat, linker/OS mismatch, shared `CARGO_TARGET_DIR`, outdated setup block — verify with `cargoy setup --check`). Apply its fix hint, e.g. `cargoy init --profile local-fast --write` (single repo) or `cargoy init --profile multi-worktree --write` (parallel git worktrees with sccache).
- Never share one `CARGO_TARGET_DIR` across parallel worktree agents; keep per-worktree `target/` and run `cargoy gc --apply` (add `--merged` or `--merged-only` for clean merged worktrees, `--match PATTERN` to scope by branch/path, `--remove-merged-worktrees` to remove clean merged worktrees themselves, `--sweep-build-hashes` / `--superseded` for Cargo 1.100 per-unit build hashes, `--sweep-incremental` for unused incremental dirs under sccache, `--scan-root` / `--all` across repos) to reclaim space.
- Full workflow: https://github.com/lengyuqu/cargoy/blob/main/SKILL.md
<!-- cargoy:managed:end -->
