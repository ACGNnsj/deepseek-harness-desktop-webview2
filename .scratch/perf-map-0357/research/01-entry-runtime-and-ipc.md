# 01 入口运行时与 IPC 复测（基线 93f8fb78 / v0.35.7）

## 基线与测量环境

- 基线：远端 main 与 v0.35.7 标签同指 `93f8fb780cd6793d7c1acedf24117d125a6795dc`（`git ls-remote origin main refs/tags/v0.35.7`，2026-12-12 两次核对一致）。本地 tag 对象为同题异 SHA 的旧谱系，不作判定依据。
- 代码等价性：本地工作树 HEAD 与 `origin/main` 的 tree 均为 `1bef7ea04aa76c0cccd485d82a3c5309a4a9c082`（`git rev-parse HEAD^{tree}` 与 `git rev-parse origin/main^{tree}` 相同，`git diff HEAD origin/main` 为空），故以下源码核算即基线代码核算。
- 环境指纹：MSYS_NT-10.0-26300 x86_64、30 核；node v26.15.0、pnpm 11.7.0、rustc 1.100.1、Python 3.15.2、vitest 5.1.2。复跑：`node --version; pnpm --version; rustc --version; python --version`。
- 修复归属：`30561aaa`（2026-12-10「设置写入少一次 IPC，前端日志批量落盘」）已在基线内：`git merge-base --is-ancestor 30561aaa 93f8fb78` 返回 yes。
- 本票脚本（同口径新写，旧 `research/scripts/` 不存在）：`scripts/parse-startup-logs.py`（rev `2e9e11a4…`）、`scripts/count-ipc-window.py`（rev `0770bb4e…`），均经 `ops_stat` 验证落盘后复跑。
- 约束内未测项：桌面端现场冷启动需前台启动二进制，与本票 AFK 禁令冲突，未测（列入「待拍板」）；安装器未解包逐文件核验，网络 TLS 超时（见 P1）。

## 结论速览

| 项 | 旧结论 | 基线现状 | 判定 |
| --- | --- | --- | --- |
| P1 不随包 Electron 运行时 | 代码侧已完成，待 CI 产物复核 | 配置/CI/资产三证均无 Electron runtime | 已彻底收口（未解包级证据） |
| P3 设置写入 IPC | 发起窗口 3 次 | 发起窗口 2 次 | 旧数字已变化（30561aaa 已修） |
| P4 前端日志三件套 | 逐条 IPC + flush + metadata | 每批 1 IPC + 1 flush + 1 metadata | 旧结论已消除 |
| 启动分段耗时 | logger_ready≈0ms、context_ready≈280ms | 打点代码路径未变，沿用 12-08 六样本 | 口径成立，基线现场值待拍板 |

## 启动分段耗时（STARTUP_BOOT 打点）

- 打点位置（基线代码）：`apps/desktop/src-tauri/src/lib.rs:48` `STARTUP_BOOT: name=logger_ready`、`:64` `name=context_ready`；另有 `STARTUP_STEP restore_env_ms`（:54）、`STARTUP_STEP generate_context_ms`（:57）经 stderr 输出、不进日志文件。复跑：`rg -n STARTUP_ apps/desktop/src-tauri/src/lib.rs`。
- 谱系：两处 STARTUP_BOOT 自 `ccc6fb7c`（2026-10-29）未变（`git blame -L 47,66 apps/desktop/src-tauri/src/lib.rs`）；2026-12-08 样本之后 lib.rs 唯一改动为 `bb4b932c`（单实例 claim/install 改名，位于 context_ready 之后），两段打点的代码路径不变。复跑：`git log --format='%h %ad %s' --date=short --since=2026-12-08 origin/main -- apps/desktop/src-tauri/src/lib.rs`。
- 样本（2026-12-08 22:17Z，`baselines/20261209-061707-startup-none/run-01..06/app-data/logs/desktop.log`，n=6，修复提交之前同机样本）：logger_ready = [0,1,1,0,0,1] ms，中位 0.5 ms；context_ready = [277,286,283,274,271,287] ms，中位 280 ms、均值 279.7 ms、范围 271–287 ms。复跑：`python .scratch/perf-map-0357/research/scripts/parse-startup-logs.py .scratch/perf-feature-map/baselines/20261209-061707-startup-none/run-*/app-data/logs/desktop.log`。
- 判定：口径与量级仍成立；基线（93f8fb78）现场冷启动十次取样未测——需前台启动，待拍板是否在有人值守时补测。

## P3 设置写入 IPC 次数

- 修复前（`30561aaa` diff 为证）：`update()` = `invoke(update_app_config)` + `await refresh()`（再 `invoke(get_app_config)`），且 Rust 写入后广播 `setting_updated`，发起窗口自身监听器再触发一次 `refresh()`，合计 3 次 invoke。复跑：`git show 30561aaa -- apps/desktop/src/store/modules/setting/store.ts`。
- 现行写入链：`store.ts:32-38` `update()` 只发 1 次 `invoke(update_app_config)` 并以返回值 `$patch`（revision 守卫防旧响应覆盖）；Rust 侧 `bridge/config.rs` `update_app_config` 返回完整 Setting，`config/setting.rs` 的 `try_update_store_dat_setting` 写后 `emit_setting` 广播一次（`setting.rs:445`，全文 emit 调用点 2 处含整对象写入路径）。复跑：`python .scratch/perf-map-0357/research/scripts/count-ipc-window.py apps/desktop`（输出含 emit_setting 调用点 2）。
- 现行发起窗口计数：`update_app_config` ×1 + 广播回响的 `get_app_config` ×1（`store.ts:63` 监听器忽略 payload、强制重读一次，注释见 store.ts:62「事件仅触发重读」）= 2 次；其他窗口每次写入收 1 次 `get_app_config`。
- 实测佐证：既有单测 `store.test.ts` 13 条全绿（含 revision 丢弃、失败不落盘等用例），不修改任何产品代码即可复跑：`CI=true node ../../node_modules/vitest/vitest.mjs run src/store/modules/setting/store.test.ts`（workdir `apps/desktop`）。Rust 侧 `config::setting` 26 条单测全绿：`cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --lib config::setting`。
- 判定：旧结论「3 次 IPC」已变化，现行发起窗口 2 次。残余 1 次为跨窗口一致性重读（payload 已携带全量值仍重读），是否改为直接消费 payload 属待拍板。

## P4 前端日志 IPC 与 flush/metadata 量

- 修复前（`30561aaa` diff 为证）：`forwardToRust` 每条日志一次 `invoke(log_frontend)`；Rust `log_frontend` 逐条走 `append_bytes`（每次 write + flush + rotate_if_needed 里的 metadata），即逐条 IPC + flush + metadata 三件套。复跑：`git show 30561aaa -- apps/desktop/src/utils/logger.ts`。
- 现行前端（`apps/desktop/src/utils/logger.ts:76-115`）：`pending` 队列合并，`FLUSH_DELAY_MS=120`、`FLUSH_MAX_ENTRIES=200`；满 200 条、120ms 定时、`pagehide`/`beforeunload` 任一触发 flush；全文件仅 1 处 `invoke(log_frontend_batch)`（:92），单发 `invoke(log_frontend)` 调用点为 0。复跑：`python .scratch/perf-map-0357/research/scripts/count-ipc-window.py apps/desktop`。
- 现行 Rust（`apps/desktop/src-tauri/src/logger/mod.rs:343-357`）：`log_frontend_batch` 空批直接返回；整批拼成一个 String；一次 `FRONTDESK_WRITER` 加锁；一次 `append_bytes`（内含一次 write_all、一次 `f.flush()`（:167）、一次 `rotate_if_needed`（内含全文件唯一 1 处 `f.metadata()`（:139）））。全文 `f.flush()` 调用点 3 处（:167/:180/:191）、`f.metadata()` 1 处。复跑：`rg -n "f\.flush\(\)|f\.metadata\(\)" apps/desktop/src-tauri/src/logger/mod.rs`。
- 量级换算：设同一 120ms 窗口内有 N 条前端日志，修复前 = N 次 IPC + N 次 flush + N 次 metadata；现行 = 1 次 IPC + 1 次 flush + 1 次 metadata（N≥200 时按 200 封顶分批）。批内仍有逐条 `emit_frontend_stdout` 的 tracing 格式化（CPU 开销、无文件写入），不计入文件 IO 三件套。
- 实测佐证：Rust `logger` 9 条单测全绿：`cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --lib logger`。旧单发命令 `log_frontend` 仍在 Rust 注册（`builder.rs:1729`）但前端已无调用方，属保留面非热路径。
- 判定：旧结论「逐条 IPC 三件套」已消除，现行每批 1+1+1。残余逐条 stdout 格式化量级未单独测，待拍板是否立项。

## P1 产物是否含 Electron runtime/

- 打包资源清单（基线）：`tauri.conf.json:44-47` `bundle.resources` 仅含 `resources` 目录与 `icons/32x32.png`；`resources/` 入库文件仅 2 个（`README.md`、`manifest.jsonc`，后者为 pnpm/git/dsh 依赖引擎清单，无 electron 条目）；nightly 叠加配置 `tauri.nightly.conf.json:30-32` 仅多 `icons/nightly/32x32.png`。复跑：`git ls-files apps/desktop/src-tauri/resources`；`rg -n resources apps/desktop/src-tauri/tauri.conf.json apps/desktop/src-tauri/tauri.nightly.conf.json`。
- 构建脚本：`build.rs`（全文 47 行）只做 rerun-if-changed 声明与 `tauri_build::try_build`，无任何 runtime 拷贝。复跑：`rg -n runtime apps/desktop/src-tauri/build.rs`（无命中）。
- CI 守卫：`.github/workflows/build-windows.yml:97-100` 注释直言「本仓发布线走 Wry，不产出 Electron 运行时」；校验步在 marker `runtime/win32-arm64/electron-rs.json` 缺失时输出 notice 后 exit 0，仅实验 Electron 链才会走完整校验。复跑：`rg -n "Electron runtime" .github/workflows/build-windows.yml`。
- 发布资产（v0.35.7，2026-12-12 两次实时核对）：共 15 个资产，Windows `x64-setup.exe` 12,023,558 B、`arm64-setup.exe` 11,349,024 B、MSI 约 18.2–18.7 MB，无含 runtime/Electron 字样的资产名；体积比含 Chromium 全量运行时的量级低一个数量级以上。复跑：`gh release view v0.35.7 --repo ACGNnsj/deepseek-harness-desktop-webview2 --json assets --jq "[.assets[]|{name,size}]"`。
- 边界：`crates/electron-rs`、`crates/tauri-runtime-electron` 仍在仓库中（`git ls-tree --name-only origin/main crates/`），但不在 bundle.resources 链上；桌面 `Cargo.toml` grep electron 为 0 命中（前端 package.json 仍声明 `tauri-runtime-electron` JS 依赖，属渲染侧引用、非原生运行时随包）。
- 未达成的证据：`THIRD_PARTY_NOTICES.md`（3,955 B）两次下载均 TLS 超时，内容未验；安装器未解包做逐文件清单核验。复跑：`gh release download v0.35.7 --pattern THIRD_PARTY_NOTICES.md --dir .scratch/perf-map-0357/research/raw --clobber`。
- 判定：P1 在「配置清单 + CI 构建链 + 发布资产体积」三证层面彻底收口；解包级逐文件核验待拍板（需可用网络下载 NSIS 包后解包比对）。

## 待拍板

1. 基线现场冷启动十次取样（前台启动二进制，违反本票 AFK 禁令）：是否在有人值守环境补测 STARTUP_BOOT 两段 + STARTUP_STEP 两段？
2. P3 残余：`setting_updated` 监听器忽略 payload 强制重读（发起窗口恒多 1 次 `get_app_config`）是否改为直接消费事件全量值？
3. P4 残余：批内逐条 stdout tracing 格式化是否需要立项计量？
4. P1 补强：是否下载 NSIS 安装包解包核验文件清单（当前网络 TLS 超时），或接受现有三证收口？

## 复跑命令汇总

- 启动样本解析：`python .scratch/perf-map-0357/research/scripts/parse-startup-logs.py .scratch/perf-feature-map/baselines/20261209-061707-startup-none/run-*/app-data/logs/desktop.log`
- IPC 窗口核算：`python .scratch/perf-map-0357/research/scripts/count-ipc-window.py apps/desktop`
- 设置单测：`CI=true node ../../node_modules/vitest/vitest.mjs run src/store/modules/setting/store.test.ts`（workdir `apps/desktop`）
- Rust 单测：`cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --lib logger`、`cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --lib config::setting`
- 发布资产：`gh release view v0.35.7 --repo ACGNnsj/deepseek-harness-desktop-webview2 --json assets --jq "[.assets[]|{name,size}]"`

注：测试数字为既有单测全绿记录（store 13、logger 9、setting 26），非本票新增断言；本票零产品代码改动，脚本只读源码与样本日志。
