# 01 启动与就绪链路基线（v0.37.9 / Harness Core 0.4.1-alpha.2）

- **基线**: `ACGNnsj/deepseek-harness-desktop-webview2` `main` @ `850b5b9`（`v0.37.9` + `source/deepseek-harness` `dsh-v0.4.1-alpha.2`）
- **调研分支**: `research/perf-0379-startup`
- **范围**: Rust 宿主启动链、**Core Provisioning**、**Toolchain Resolution**、**Harness Supervisor** / **Process Job**、**Shell Chrome**、前端壳层（`main.tsx` / `shell.tsx` / **Boot Token** / **Readiness Commit** / `injected/` / Vite 构建拆分）、以及 `0.35.7` (#102) 与既有优化的回归核验。
- **原则**: 所有结论均直接锚定当前工作树源码路径、函数名与行号；未在 Windows 真机实测的耗时一律不作数值臆测，仅标注源码注释中已有记录或列出后续 `wayfinder:task` 实测探针方案。

---

## 1. 静态验证总结：既有启动修复与回归核验

| 既有修复/机制 | 位置 | 当前状态 (`850b5b9`) | 证据 |
| :--- | :--- | :--- | :--- |
| `0.35.7` (#102) 壳层注入单文件约束 | `apps/desktop/vite.shell.config.ts:95-103` | **保持 intact（未回归）** | `output: { codeSplitting: false }`，注释明确注入侧只有一个 Blob URL 无法解析相对导入；主壳独立页 `apps/desktop/vite.config.ts:21-28` 仍保留 `manualChunks` 拆分 `ui`（`@heroui/`/`@react-aria/`/`@react-stately/`）与 `react`（`react/`/`react-dom/`/`scheduler/`）。 |
| 端口检查与插件/核心准备并行化 | `apps/desktop/src-tauri/src/service/workflow/launch/mod.rs:349-471` | **保持 intact** | `tokio::join!(port_branch, plugins_and_core_branch)`；`plugins_and_core_branch` 内部保持「插件链 → 核心准备」严格串行以防并发写 `package.json` / Windows 文件句柄冲突。 |
| 孤儿清扫去重（`take_startup_sweep`） | `apps/desktop/src-tauri/src/service/workflow/sweep.rs:106-113`、`launch/mod.rs:285-305` | **保持 intact** | 通过 `workflow.startup_sweep_done` 原子标记确保同一启动周期内仅执行一次全量进程快照枚举。 |
| **Readiness Commit** 仅复核内存 ownership | `apps/desktop/src/store/modules/harness/boot-commit.ts:50-66`、`service/workflow/health.rs:54-56` | **保持 intact** | 注释记录此前重跑全量探测会延迟挂载（源码注释称实测 93 个 / 18MB / 311ms）；现改为调用纯内存 `commands.harnessOwnership()`。 |
| 就绪探测双间隔（快扫 vs 常规） | `apps/desktop/src/store/modules/harness/constants.ts:31-42`、`readiness.ts:185-194` | **保持 intact** | `notListening` / `bootPending` 走 `HEALTH_PROBE_FAST_RETRY_INTERVAL = 250ms`；其余走 `HEALTH_PROBE_INTERVAL = 1000ms`。 |
| 端口释放等待无固定睡眠 | `apps/desktop/src-tauri/src/service/workflow/utils/mod.rs:66-77` | **保持 intact** | `wait_for_port_release` 在端口本就空闲时立即返回；仅占用时每 `10ms` 轮询至上限 `PORT_RELEASE_WAIT = 1500ms`（`launch/mod.rs:38`）。 |
| 前端 `boot()` 首轮元数据并发 | `apps/desktop/src/store/modules/harness/boot.ts:263-267` | **保持 intact** | `Promise.all([getRuntimeInfo(), setting.refresh(), runtimeReady()])`。 |

> **说明（#102 历史追溯）**：当前仓库 git 历史中 `apps/desktop/vite.shell.config.ts` 仅保留到重构提交 `44ce230`（#254），未见独立标记 `0.35.7` / `#102` 的早期提交，但上述 `codeSplitting: false` 与 `manualChunks` 配置在 `850b5b9` 中均完好无损。

---

## 2. 端到端启动与就绪链路（源码实证）

### 2.1 Rust 宿主启动链

1. **进程入口与环境准备** (`apps/desktop/src-tauri/src/lib.rs:41-92`)
   - `desktop::startup::verify()`（Windows 上检查进程完整性级别 `process_integrity_level`，`desktop/startup.rs:23-36, 101-149`）
   - `logger::init()` → Unix `raise_nofile_soft_limit()` / Windows `desktop::hidden_console::ensure()` → `config::apply_process_time_zone()`
   - `service::data_dir::restore_process_env()` → `application_context()` (`tauri::generate_context!()`)
   - Windows release：`desktop::single_instance::claim` + `declare_taskbar_identity`
   - 已有埋点：`STARTUP_BOOT`（`logger_ready` / `context_ready`）和 `eprintln!("STARTUP_STEP ...")`
2. **Tauri Builder `.setup()` 主线程同步段** (`apps/desktop/src-tauri/src/desktop/builder/mod.rs:285-301`)
   - **建窗前同步调用**: `mount_events` → `autostart::init` → `detect_first_install` → `prune_cached_installers` → `disable_native_transparency_once`
   - **建窗** (`build_main_window`, `desktop/builder/mod.rs:113-184`):
     - 注入 `browser.js`、`page_locale_script`、`open_in_app.js` 及生产/dev 壳层 `shell_injection`（`desktop/shell.rs:114-142` 通过 `Blob` URL 动态 `import()` `shell.mjs`）
     - **Shell Chrome** (`desktop/builder/appearance.rs:153-238, 241-257`): 配置透明/材质/窗口图标（`ExtractIconExW` 与 `windows_supports_backdrop_material` 注册表检查均已 `OnceLock` 缓存）
     - Windows 上先 `.visible(false)` → `restore_state(WINDOW_STATE_FLAGS)` → `.show()`
     - macOS 特有：`macos_double_click_script()` 在建窗期间同步执行 `Command::new("/usr/bin/defaults")`（`desktop/builder/scripts.rs:46-64`）
   - **建窗后同步调用 `builder::setup()`** (`desktop/builder/mod.rs:49-111`):
     - 同步执行 `remove_legacy_bundled_plugins`、`heal_shadowed_bundled_plugins`、`sweep_orphan_harness`、`heal_stale_pnpm_metadata`、`retire_directory_core`、`ensure_desktop_profile`、`instances::bind_window`、`scheduler::start`、`deep_link::init`
     - 之后才 `tauri::async_runtime::spawn` 异步触发 `prune_stale_slots`、`auto_start`（`workflow::start`）与 `cli::sync_from_settings`
3. **Core Provisioning** (`apps/desktop/src-tauri/src/service/workflow/provisioning/mod.rs`)
   - `runtime_ready()`（508-515 行）：先 `recover_interrupted_pkg_commits()`，再 `inspect_local_state()`（`tauri_adapter.rs:60-111` 同步检测 `Dsh`/`Npm`/`Pnpm`/`Git`、读取设置与版本元数据）
   - `install_dependencies()`（605-686 行）：支持 **Record Healing** 捷径（620-629 行）和辅助依赖补装捷径（632-642 行），避免不必要的核心更新检查
   - 下载侧（`service/download/core/mod.rs:120-168`）：流式计算 SHA-256（避免二次全包扫描），单源重试最多 `MAX_DOWNLOAD_ATTEMPTS = 5` 次，退避 `2s/4s/8s/8s`，单连接超时 `20s` / 读超时 `30s`
4. **Harness 启动编排与 Harness Supervisor** (`service/workflow/launch/mod.rs`, `prepare.rs`, `supervise/mod.rs`, `supervise/prepare.rs`, `win_spawn/`)
   - `launch_with_optional_transition()`（`launch/mod.rs:194-508`）已自带 `STARTUP_PHASE` 埋点（`resolve`、`profile_prepare`、`stale_sweep_and_port`、`retire_deprecated_plugins`、`ensure_internal_plugins`、`ensure_preset_plugins`、`prepare_active_runtime`、`patch_entry_preflight`、`pre_spawn_setup`、`spawn_and_register`）
   - `tokio::join!(port_branch, plugins_and_core_branch)`（468-469 行）
   - `launch_prepared()`（`supervise/mod.rs:254-509`）：串行执行 `prepare_native_bridge` → `resolve_node_abs` → `prepare_launch_env`（内含 async `harness_prefer_bundled_pnpm_from`）→ `prepare_pre_spawn`（内含 `reconcile_and_preflight_plugins`、`configure_harness_heap`、`reset_active_profile_root`、`local_plugin_hmr_sync_at`）
   - **Harness Supervisor** 在独立线程 `"harness-startup"` 上运行 `supervise_harness()`（`supervise/mod.rs:129-252`）：
     - 最多重试 `1..=3` 次（针对 `DUPLICATE_LOADER_ENTRY`）
     - 子进程登记后即刻 `started.send(Ok(()))`（194-196 行），**不等 HTTP 就绪**
     - 早期退出探测窗口 `wait(Some(2500ms))`（223 行）；Unix 使用 `try_wait` + `20ms` sleep 轮询（91-97 行），Windows 使用 `WaitForSingleObject`（54 行）
     - 早期退出后 `signature.recv_timeout(250ms)`（236 行）
   - Windows **Process Job** (`service/workflow/win_spawn/mod.rs`, `job.rs`):
     - `LIFETIME_JOB`（`OnceLock<io::Result<ProcessJob>>`，`win_spawn/mod.rs:98-102`）带 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`
     - `probe_in_job()`（`win_spawn/job.rs:51-173`）：8s 超时 / `5ms` 轮询 `PeekNamedPipe` + `WaitForSingleObject`；清理等待 5s / `5ms` 轮询
5. **Toolchain Resolution** (`service/toolchain/resolve/mod.rs`, `probe.rs`)
   - `resolve_with_probe()` 依次探测 user node/npm/pnpm 及（bundled 模式下）bundled node/npm/pnpm
   - `SystemProbe` 每次未缓存探测都经 `run_bounded()` 拉起真实子进程（`PROBE_TIMEOUT = 8s`，`try_wait` + `15ms` sleep 轮询，`probe.rs:11, 42-97`）

### 2.2 前端壳层启动链

1. **双入口形态**
   - 独立壳层页（dev / 未注入）：`apps/desktop/src/main.tsx:25-41`
   - 注入形态（生产）：`desktop/shell.rs:115-136` 通过 `Blob` URL 动态 `import()` `shell.mjs` 并调用 `startShell()`（`apps/desktop/src/shell.tsx:222-250`）
   - `shell.tsx:151-213` 创建 Shadow DOM，注入 `SHELL_CSS` 与 light DOM 的 `@property` 样式、drag neutralizer、overlay inset、darwin edge 样式，并挂载两个 `MutationObserver`（主题与 portal overlay）。
2. **Boot Token 状态机** (`apps/desktop/src/store/modules/harness/boot.ts`)
   - `initialize()`（52-84 行）：并发注册 4 个事件监听器（`recovery`/`internalPhase`/`processExit`/`pluginBootFailure`）；若 `isHostedServiceDocument()` 直接 `setting.refresh()` + 异步更新检查后返回。
   - `boot()`（207-442 行）：递增 `runtime.bootToken`，并发拉取 `getRuntimeInfo()` / `setting.refresh()` / `runtimeReady()`（263-267 行）；随后串行执行 `pkgDirectoryRepairPending`（278-280 行）→ 按需 `installDependencies` → `ensureInternalPlugins`（带 `waitForActivityTask`，无活动上限 `30s` / 绝对上限 `600s` / 检查间隔 `1s`）→ `getPreinstallPending`（373 行）→ `launchAndWait(token)`（386 行）。
   - `launchAndWait()`（111-204 行）：`launchHarness()` → `getRuntimeInfo()` → `pollHarnessReadiness()`（无活动上限 `240s` / 绝对上限 `360s`，间隔 `250ms` 快扫 / `1000ms` 常规，`constants.ts:31-54`）→ `commitReadiness()`（**Readiness Commit**，`boot-commit.ts:42-90`）。
3. **注入脚本** (`apps/desktop/src/injected/`)
   - `scripts/build-injected.ts:13-45` 以 `minify: false`、IIFE 产出 `browser.js`、`plugin_boot.js`、`open_in_app.js`（release 编译期 `include_str!`，`desktop/builder/scripts.rs:112-120`）。
   - `plugin-boot/index.ts:13-155` 在 guest 文档上挂载全文档 `MutationObserver`（`childList: true, subtree: true`，`150ms` 节流）+ `1000ms` `setInterval`，`15s` 未见 `[data-dsh-boot]` 自动停机，最长 `120s`。
   - `browser/index.ts:44-147` 同步安装 notification/drop/clipboard 桥与 `dsh-webview` custom element。

---

## 3. 瓶颈清单：静态可证 vs 需 Windows 真机实测

### (a) 静态可证的串行/重复/阻塞点（精确源码引用）

| 优先级 | 瓶颈 | 位置 | 说明 |
| :---: | :--- | :--- | :--- |
| P0 | `builder::setup()` 主线程同步清扫孤儿进程 | `desktop/builder/mod.rs:57`、`service/workflow/sweep.rs:85-119` | `sweep_orphan_harness` 在 `auto_start` 异步任务启动**之前**同步运行于 Tauri setup 线程；源码注释 `launch/mod.rs:286-287` 明确记录 Windows 上一次全量进程快照枚举约 `0.3–0.6s`。 |
| P1 | `get_store_dat_setting()` 无内存缓存，启动链高频加锁读盘 | `config/setting/mod.rs:749-757`、`desktop/builder/mod.rs:120,293`、`appearance.rs:157,226,243`、`scripts.rs:82`、`tauri_adapter.rs:65,102,106,107` | 每次调用都获取 `setting_lock` 并执行 `read_store_dat_setting(app_handle)`；在 `build_main_window` 和 `capture_local_state` 中单次启动即重复调用多次。 |
| P1 | `launch_with_optional_transition` 中 `plugins_and_core_branch` 与 `prepare_launch_env` 多段串行 | `launch/mod.rs:439-463`、`supervise/mod.rs:321-359` | `ensure_internal_plugins` → `ensure_preset_plugins` → `prepare_active_runtime` → `prepare_launch_env`（`harness_prefer_bundled_pnpm_from`）→ `reconcile_and_preflight_plugins` → `configure_harness_heap` 严格串行；任一子阶段发生子进程探测或锁竞争均直接拉长冷启动。 |
| P2 | 前端 `boot()` 与后端 `auto_start` 重复调用 `ensure_internal_plugins` / 触发 `core_transition_lock` 等待 | `apps/desktop/src/store/modules/harness/boot.ts:304-314`、`desktop/builder/mod.rs:86-100`、`launch/mod.rs:228-239` | `launch_with_optional_transition` 获取 `core_transition_lock` 失败时以 `20ms` 间隔循环重试；前端 `boot()` 也会独立调用 `commands.ensureInternalPlugins()`，需关注双端并发时的串行排队。 |
| P2 | `SystemProbe` 未缓存场景下同步子进程探测与 `15ms` 轮询 | `service/toolchain/probe.rs:42-97`、`service/toolchain/resolve/mod.rs:52-299` | 每次探测启动真实 Node/npm/pnpm 进程，受 `PROBE_TIMEOUT = 8s` 约束；`bundled_mode` 失败时存在回退二次探测路径。 |
| P2 | `dist.injected/*.js` 构建未 minify | `apps/desktop/scripts/build-injected.ts:32` | `minify: false`，且 `browser.js` / `open_in_app.js` 在主窗口与每个 guest WebView 初始化时均注入解析。 |
| P3 | `vite.shell.config.ts` 因 Blob URL 限制全量单文件内联 | `apps/desktop/vite.shell.config.ts:95-103` | `codeSplitting: false` 且将 CSS 字符串直接内联进 `shell.mjs`，每次新建主窗口/重载文档均需重新解析整份 `shell.mjs` 字符串并通过 `Blob` URL 动态 `import()`。 |
| P3 | macOS 建窗期同步调用 `/usr/bin/defaults` | `apps/desktop/src-tauri/src/desktop/builder/scripts.rs:46-64` | 仅影响 macOS，在 `with_shell_chrome` 内同步 fork 外部进程。 |
| P3 | `plugin-boot` 注入脚本全文档 `MutationObserver` + 1s 轮询 | `apps/desktop/src/injected/plugin-boot/index.ts:135-149` | 仅针对 guest 文档；若无 `[data-dsh-boot]` 元素会在 15s 后停止，但在前 15s（或存在该元素最多 120s）内会随 DOM 变动节流（150ms）触发 `querySelector`。 |

### (b) 需 Windows 真机实测的项目与探针建议（后续 `wayfinder:task`）

本调研在无 Windows 真机环境下完成，以下耗时必须通过 Windows 实机采集：

1. **宿主冷/热启动各阶段耗时**：采集 `desktop.log` 中已有的 `STARTUP_BOOT`（`logger_ready`、`context_ready`）和 `STARTUP_PHASE`（`resolve`、`profile_prepare`、`stale_sweep_and_port`、`retire_deprecated_plugins`、`ensure_internal_plugins`、`ensure_preset_plugins`、`prepare_active_runtime`、`patch_entry_preflight`、`pre_spawn_setup`、`spawn_and_register`）。
2. **`builder::setup()` 主线程同步耗时**：在 `desktop/builder/mod.rs:285-301` 及 `setup()` 内部（尤其是 `sweep_orphan_harness`、`heal_shadowed_bundled_plugins`、`heal_stale_pnpm_metadata`、`retire_directory_core`）补点，量化「建窗 → `.show()` → `auto_start` 派发」的时间空洞。
3. **`get_store_dat_setting()` 实际读盘开销**：统计单次冷启动期间调用次数与累计耗时（重点验证 Windows Defender 实时扫描影响）。
4. **前端 `boot()` 到 **Readiness Commit** 端到端分布**：利用 `boot.ts` / `launchAndWait()` 已有的 `console.warn` / `document.documentElement.dataset.dshBoot` / `dataset.dshLaunch` 标记，记录 `begin` → `runtime-ready` → `internal-plugins` → `launch` → `poll-readiness` → `readiness-ok` → `readiness-committed` 的冷/热启动 p50/p90。
5. **Harness Core `0.4.1-alpha.2` 首包与加载耗时**：实测 `shell.mjs`、`dist.injected/*.js` 的产物体积与 WebView2 解析耗时，以及 `0.4.1-alpha.2` 子进程从 spawn 到首次端口监听的延迟。
6. **最小采集脚本建议**：编写 PowerShell 脚本在清理/保留缓存两种模式下启动 release exe，自动解析 `desktop.log` 中最新一次启动的 `STARTUP_BOOT` / `STARTUP_PHASE` 行并输出阶段汇总表。

---

## 4. UNVERIFIED / GAPS

UNVERIFIED / GAPS:
- Windows 真机冷启动/热启动实测耗时（受沙箱无 Windows 环境限制，均列于第 3(b) 节）。
- `dist.shell/shell.mjs` 与 `dist.injected/*.js` 的实际构建字节大小（遵循约束未执行 `pnpm install` / 完整前端构建）。
- `0.35.7` (#102) 的原始 commit diff（当前克隆历史未完整包含该早期提交；但已核验现行 `vite.config.ts` 与 `vite.shell.config.ts` 状态）。
- `source/deepseek-harness` `0.4.1-alpha.2` 内部 JS/Node 启动细节（本票聚焦桌面壳层与宿主链路，核心内部加载留待后续专项票）。
