# 内存、磁盘残留与构建产物体积基线摸底（#281）

- **基线版本**：`ACGNnsj/deepseek-harness-desktop-webview2` `main` `850b5b9`（`v0.37.9` + **Harness Core** `0.4.1-alpha.2`）
- **调研范围**：WebView 生命周期与内存缓冲、**Desktop Cleanup** 之外的磁盘增长路径、Rust/Vite/内置插件构建与分发体积配置
- **调研限制**：本环境为 Linux 无界面沙箱且磁盘限额 4GB，未执行 `pnpm install`、`cargo build` 或 Windows 实机测量；所有结论均直接引用仓库源码与配置文件，需实机数据项已在第 4 节单列。

---

## 1. 内存占用与 WebView 生命周期

### 1.1 多窗口 / 子 WebView 创建与隔离模型

| 形态 | 创建入口 | 隔离方式 | 后台节流策略 | 释放/销毁路径 |
| --- | --- | --- | --- | --- |
| 主壳层窗口 (`main`) | `desktop/builder/mod.rs:113-184` (`build_main_window`) | 默认应用数据目录 | 未显式禁用 | `CloseRequested` 默认 `hide()` 常驻（仅 `CLOSE_ACTION_QUIT` 时 `exit(0)`），见 `builder/events.rs:226-251` |
| 次级/独立壳层窗口 (`window-<seq>`) | `desktop/builder/mod.rs:252-272` (`build_extra_window`) / `desktop/window/remote.rs:229-281` (`create_app_window`) | 默认应用数据目录；按 `profile` 绑定独立实例 | 未显式禁用 | 关窗时标记 `intentional_close`，`Destroyed` 调用 `destroy_session` + `close_harness_documents` + `take_browser_guests`（`builder/events.rs:227-277`） |
| Harness 宿主子 WebView (`harness-<seq>`) | `desktop/window/harness/mod.rs:325-466` (`prepare_harness_webview`) | 与父窗口共享数据目录，动态注入 capability 与初始化脚本 | **显式禁用**：`BackgroundThrottlingPolicy::Disabled`（`harness/mod.rs:403`） | `release_harness_webview`（`harness/mod.rs:470-502`）关闭子 WebView、移除 `view_params`/`harness_docs` 并调用 `forget_browser_guests` |
| 内嵌浏览器子 WebView (`browser-<seq>`) | `desktop/window/guest.rs:366-507` (`acquire_browser_guest`) | **独立 UserDataFolder**：`app_data_dir/browser/dsh-browser-{key}`（`guest.rs:392-397, 436`） | **显式禁用**：`BackgroundThrottlingPolicy::Disabled`（`guest.rs:437`） | `release_browser_guest`（`guest.rs:682-708`）仅 `guest.close()`，**不删除数据目录** |

### 1.2 关键内存驻留与生命周期风险点

1. **多 WebView2 进程树与禁用后台节流**
   - `acquire_browser_guest` 为每个认证工作区 key 分配独立的 `data_directory`（`guest.rs:392-397, 436`）；在 WebView2 下不同 UserDataFolder 会拉起各自独立的浏览器进程树，叠加 `BackgroundThrottlingPolicy::Disabled`（`guest.rs:437`、`harness/mod.rs:403`），隐藏态的 guest 与 **Harness Core** 子 WebView 仍保持活跃渲染/定时器。
   - 主窗口 `main` 在非退出模式下点关闭仅执行 `window.hide()`（`builder/events.rs:249-250`），WebView 进程与内存保持常驻。
2. **动态 Capability 只增不减**
   - `prepare_harness_webview` 每次创建 `harness-<seq>` 都调用 `app.add_capability(capability.to_string())`（`harness/mod.rs:437-439`），但 `release_harness_webview`（`harness/mod.rs:470-502`）与窗口销毁路径均未回收对应 capability（长会话高频重建子 WebView 会缓慢累积内存条目）。
3. **无界导航历史栈**
   - `BrowserGuestEntry`（`guest.rs:34-44, 78-91`）自持 `history: Vec<String>`，每次新导航 `push` URL 且无上限裁剪；仅在前端主动调用 `browser_guest_history(action: "clear")`（`guest.rs:543-551`）时收敛为当前项。
4. **整包内存下载与解压峰值**
   - `service/download/core/mod.rs:35-38`（`download_file`）将远程归档完整读入 `Vec<u8>`，再传入 `service/download/core/staging.rs:319-324`（`ensure_extract`）；安装大型 **Harness Core** 或 **Auxiliary Dependency** 压缩包时，Rust 进程堆内存峰值至少等同于完整压缩包体积（另加扩容开销）。
5. **已有内存上限控制（正面基线）**
   - **Drop Grant**（`desktop/drop/grant.rs:7-8`）：`DROP_GRANT_TTL = 30s`，`DROP_GRANT_MAX_ENTRIES = 256`，并按 TTL 淘汰。
   - 前端日志缓冲均已做 `slice(-N)` 截断：
     - `apps/desktop/src/hooks/use-remote.ts:51,115`：`MAX_REMOTE_EVENT_LINES = 500`
     - `apps/desktop/src/store/modules/plugins/presenter.ts:65` & `store.ts:41`：`LOG_LIMIT = 200`
     - `apps/desktop/src/store/modules/preinstall/store.ts:16,91`：`LOG_LIMIT = 200`
     - `apps/desktop/src/hooks/use-data-dir.ts:23,112`：`LOG_LIMIT = 8`
     - `apps/desktop/src/ui/config/components/core-download-panel.logic.ts:8,24`：`PROGRESS_LOG_LIMIT = 8`
     - `apps/desktop/src/components/panel.tsx:10,127`：`LOG_LIMIT = 5`
   - `WindowRegistry` 在窗口销毁时完整摘除 `harness_docs`、`view_params`、`restart` 与 `browser_guests`（`desktop/window_session.rs:81-119, 362-376`）。

---

## 2. 磁盘增长与清理覆盖审计（**Desktop Cleanup** 之外）

### 2.1 各目录残留与回收策略矩阵

| 路径/模块 | 用途 | 清理/回收机制 | 是否纳入 **Desktop Cleanup** | 残留风险评估 |
| --- | --- | --- | --- | --- |
| `desktop/cleanup.rs` + `service/core/version/cleanup.rs` | 非激活 **Harness Core** 旧槽位与闲置 `dsh-browser-*` 目录 | 手动 `preview()`/`execute()`，受 **Cleanup Scope Guard**（`cleanup.rs:112-122`，`CLEANUP_SCOPE_CHANGED`）保护；启动时另跑 `prune_stale_slots`（`builder/mod.rs:68-73`） | 是 | 启动自动回收常量：`SLOT_PRUNE_KEEP = 2`（`service/core/version/mod.rs:29`），`LEGACY_FORMAT_PRUNE_KEEP = 0`（`mod.rs:35`）；若启动时有运行中核心进程则跳过（`cleanup.rs:290-296`） |
| `browser/dsh-browser-<key>` (`desktop/window/guest.rs`) | 内嵌浏览器 WebView2 独立 UserDataFolder（含登录态与缓存） | `release_browser_guest` 不删目录（`guest.rs:699-700`）；仅通过手动 **Desktop Cleanup** 删除无活跃 lease 的目录（`delete_browser_guest_dir_if_idle`, `guest.rs:221-251`） | 是（需用户确认） | **高**：每个工作区 key 一份独立 Chromium 缓存与存储，不手动清理会持续膨胀 |
| `$DSH_HOME/.plugin-backups/<id>.tgz` (**Plugin Snapshot**, `service/plugin/snapshot/`) | 插件安装/升级前原子快照（每插件单份覆盖式） | 卸载时 `delete_best_effort`（`snapshot/mod.rs:234-238`）；还原临时目录 `.staging-*`/`.backup-*` 在正常与错误分支均 `remove_dir_all`（`snapshot/mod.rs:285-340`） | **否** | **中**：长期保留且无总配额上限；若进程在还原中途被强杀，`.staging-*`/`.backup-*` 无启动扫描兜底 |
| `service/download/core/staging.rs` (**Staged Install**) | `.<leaf>.installing-<pid>-<seq>` 暂存目录与 `.<leaf>.backup` 回滚目录 | 下次安装同一 `dest` 时调 `remove_stale_staging`（`staging.rs:264-307, 338`）；切换成功后删 backup（`staging.rs:189-192`） | **否** | **中**：若崩溃后不再重装同一版本槽位，数百 MB 暂存/备份目录会留在磁盘上 |
| `logs/desktop.log` & `logs/desktop.frontdesk.log` (`logger/mod.rs`) | 后端（含 `dsh`）与前端独立滚动日志 | `SizeRotatingWriter`：`MAX_LOG_BYTES = 5 MiB`，`MAX_BACKUPS = 3`（`.1 ~ .3`），单文件上限 `4 × 5 MiB = 20 MiB`，双文件合计上限 **`40 MiB`**（`logger/mod.rs:22-25, 147-158`） | 否（有硬上限） | **低**（已封顶；注意 dev 构建按 `dev/` 目录隔离，`logger/mod.rs:70-86`） |
| `AppData/updates/` (`service/update/mod.rs`) | 桌面自更新安装包缓存 | 启动时 `prune_cached_installers`（`builder/mod.rs:290` → `service/update/mod.rs:46-48`）与自动更新开关解耦执行 | 否（自动维护） | **低**（已独立于更新开关回收旧包与残留） |

> 注：未纳入 **Desktop Cleanup** 的主要盲区为 **`$DSH_HOME/.plugin-backups/`**、**未再触发同槽位安装的 `.<leaf>.installing-*` / `.<leaf>.backup`**，以及 WebView2 默认壳层 UserDataFolder 自身的 HTTP/Code/GPU 缓存（仅在 guest 独立目录中可被一键清理，主壳层缓存无内置清理入口）。

---

## 3. 构建与分发体积基线

### 3.1 Rust 二进制配置（`apps/desktop/src-tauri/Cargo.toml`）

- **Release profile 已充分收敛体积**（`Cargo.toml:160-165`）：
  - `codegen-units = 1`
  - `lto = true`
  - `opt-level = 3`
  - `panic = "abort"`
  - `strip = true`
- **Cargo Workspace 内置纯 Rust crate**（`Cargo.toml:1-18`）：`dsh-fs-guard`、`dsh-asar`、`dsh-backup-archive`、`dsh-plugin-recovery`、`dsh-cli-shim`；额外 patch `tauri-plugin-notifications` 与 `tauri-plugin-window-state`（`Cargo.toml:153-155`）。
- **依赖体积关注点**：
  - `tauri` 开启了 `devtools`、`tray-icon`、`image-png`、`protocol-asset`、`unstable`、`dynamic-acl`（`Cargo.toml:50-59`）——release 下仍包含 devtools 能力。
  - `reqwest` 与 `tauri-plugin-http` 已统一使用 `rustls`（避免拉入 `native-tls`/`openssl`，`Cargo.toml:69-75, 95-106`）。
  - 压缩/归档栈同时包含 `zip`（`deflate-flate2-zlib-rs`）、`flate2`（`zlib-rs`）、`tar` 与 `zstd`（`zstdmt` 多线程特性，`Cargo.toml:107-112`、`dsh-backup-archive/Cargo.toml:8-11`）。
  - `image` 仅启用 `bmp`/`jpeg`/`png`；`tokio` 已按需裁剪去掉 `full`（`Cargo.toml:77, 114-115`）。
  - Windows 目标额外依赖 `winreg`、`webview2-com` 与 23 个 `windows-sys` feature（`Cargo.toml:167-194`）。

### 3.2 前端 Vite 与静态资源（`apps/desktop/vite.config.ts` / `tauri.conf.json`）

- **Vite 分包策略**（`apps/desktop/vite.config.ts:18-34`）：
  - `manualChunks` 仅拆分 `ui`（`@heroui/`、`@react-aria/`、`@react-stately/`）与 `react`（`react/`、`react-dom/`、`scheduler/`）。
  - 未显式配置 `chunkSizeWarningLimit`、`sourcemap` 或额外压缩插件。
- **静态资源磁盘占用（源文件实测 `ls -lh` / `du -sh`）**：
  - `public/`：24 KB（3 个 SVG logo，各 5.2 KB）
  - `apps/desktop/public/`：28 KB（3 个 SVG logo 各 5.2 KB + `favicon.svg` 3.6 KB）
  - `apps/desktop/src-tauri/resources/`：32 KB（`README.md` 15 KB + `manifest.jsonc` 13 KB）
  - `apps/desktop/src-tauri/icons/`：464 KB（含常规 + `nightly/` 两套图标；单个最大文件为 `nightly/icon.icns` 91 KB、`icon.icns` 89 KB、`icon.ico` 19 KB、`icon.png` 19 KB）。
  - `tauri.conf.json:45-48` 仅将 `resources` 与 `icons/32x32.png` 打入 bundle resources（不打包整个 `icons/nightly/` 目录）。

### 3.3 内置插件构建与重复内联分析（`tsdown ^0.23.13` + `dsh 0.4.1-alpha.2`）

- **公共构建配置**（`packages/builtin-plugin-config/src/index.ts`，`pnpm-workspace.yaml:193` 中 `tsdown: ^0.23.13`）：
  - `dshExternal`（`index.ts:44-52`）：仅外置 `react`、`react/jsx-runtime`、`react-dom`、`react-dom/client`、`dsh-tauri/client`、`dsh-tauri-ui/client`、`/^@deepseek-ai\//`。
  - `dshClientInline`（`index.ts:82-90`）：**每个内置插件的 client `.cjs` bundle 都会独立内联** `dsh-tauri-config`、`@tauri-apps/api`、`unstorage`/`hookable`/`ofetch`/`date-fns`/`lodash-es`、`@gravity-ui/icons`、`css-render`/`@css-render/plugin-bem`、`tailwind-variants`（凡被该插件直接 import 即会复制一份进入该插件的 `client.cjs`，存在跨插件重复打包风险）。
  - 针对 `tsdown 0.23` 的行为变化，`index.ts:131-137` 已为 `deps.dts` 显式设置 `neverBundle: true` + `alwaysBundle: dshInternalInline`，防止类型包（如 `@types/lodash-es`）被重复打包进 `.d.cts`。
  - Client 产物默认开启 `sourcemap: true` 且非 watch 模式 `minify: true`（`index.ts:148-149`）。
- **各插件 `tsdown.config.ts` 额外内联/资源项**：
  - `builtin-plugin-notification`：配置 `loader: { '.wav': 'dataurl' }`，将 **`assets/classic.wav`（260 KB）** 与 **`assets/notification.wav`（108 KB）** 合计 **368 KB 原始音频**（Base64 编码后约 490 KB）直接内联进 client JS/CJS bundle。
  - `builtin-plugin-extension`：server 内联 `smol-toml`、`yaml`；client 内联 `dompurify`、`marked`。
  - `builtin-plugin-remote`：server 内联 `qrcode`，并以 `define` 注入 `__GATEWAY_AUTH_HTML__` 与 `__REMOTE_DSH_MINIMUM__`。
  - `builtin-plugin-tauri`：client 内联 `@deepseek-ai/dsh-util-text-search`（显式覆盖 `dshExternal` 中的 `/^@deepseek-ai\//`）。
  - `builtin-plugin-model`：server 额外外置 `/^@earendil-works\//`。
  - `builtin-plugin-archive` / `builtin-plugin-ui`：仅使用默认 `defineDshConfig()`。

---

## 4. 需 Windows 实机测量的指标清单

以下指标无法从静态源码/配置推导，必须在 Windows 实机（相同 WebView2 Runtime 版本与发布包）采集基线：

1. **内存工作集（Working Set / Private Bytes）**：
   - 主窗口冷启动空闲态（Rust 宿主 + WebView2 进程树合计）
   - 隐藏到托盘 5 分钟后的驻留内存
   - 每新增 1 个独立壳层窗口（`window-<seq>`）的增量内存
   - 每打开 1 个独立 `data_directory` 的 `browser-<seq>` guest WebView 的增量内存，以及 `release_browser_guest` 后的回收量
   - 高频重建 `harness-<seq>` 子 WebView 后 Rust 宿主内存与 capability 列表增长曲线
   - 下载并解压真实 **Harness Core** 包期间 Rust 进程堆内存峰值（`Vec<u8>` 全量缓冲）
2. **磁盘实测增长**：
   - 默认主壳层 WebView2 UserDataFolder 连续使用 7 天后的体积构成
   - 每个 `browser/dsh-browser-<key>` 目录在典型浏览会话后的体积
   - `$DSH_HOME/.plugin-backups/` 与 `.<leaf>.installing-*` / `.<leaf>.backup` 在升级/中断场景下的实际占用
3. **构建与分发产物体积**：
   - `apps/desktop/src-tauri/target/release/deepseek-harness-desktop.exe` 实际大小
   - Windows NSIS 安装包最终大小
   - `apps/desktop/dist/` 各 chunk（`main`、`ui`、`react`）的 raw/gzip 大小
   - 7 个 `packages/builtin-plugin-*/dist/`（尤其 `client.cjs` 与 `client.cjs.map`）的实际体积及跨插件重复依赖占比

---

## UNVERIFIED / GAPS

- 未执行 `pnpm install`、`pnpm build`、`pnpm build:plugins` 或 `cargo build --release`（受限于 VM 4GB 磁盘限额与无 Windows/WebView2 环境），因此不含具体编译后字节数、chunk 体积或 Windows 实机内存/磁盘数据。
- `tauri-plugin-notifications` 与 `tauri-plugin-window-state` 内部实现未逐行审计。
- `service/core/version/cleanup.rs` 中 `delete_core_slots` 之后第 341-344 行仅是函数收尾日志，不影响结论。
