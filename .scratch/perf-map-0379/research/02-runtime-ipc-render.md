# 摸底：运行期 IPC、渲染与插件热路径基线（#280）

- 基线：`main` `850b5b9`（v0.37.9 + **Harness Core** `0.4.1-alpha.2`）
- 分支：`research/perf-0379-runtime`（工作树 `/tmp/wt-perf-runtime`）
- 范围：Desktop Rust IPC/宿主热路径、**Remote Gateway** / **Remote Machine** 运行期开销、前端与内置插件热路径、`0.35.7`（#102/#104）既有优化核查与 Windows 真机 profiling 清单。
- 约束说明：仅基于仓库源码静态分析与 `git log` 核验；不含任何编造耗时或 Windows 实测数据；未读取 `archive/` 目录。

---

## 1. 0.35.7（#102/#104）既有优化保留状态核查

| 优化项 | 状态 | 一手源码证据 | 备注 |
| --- | --- | --- | --- |
| 日志尾读（log tail-read） | 完好保留 | `apps/desktop/src-tauri/src/bridge/system_os/logs.rs:57-80`（`read_file_tail_bytes`）、`111-120`（`read_service_log_tail`）、`304-362`（`read_tail`） | `read_service_logs`（`182-195`）默认上限 `64 * 1024` 字节并走 `spawn_blocking`；`read_tail` 采用从文件尾向前扩窗（起步 `max(tail_window*64, 64KiB)`）避免整文件读入。 |
| 设置直消费（setting direct-consume） | 完好保留 | `apps/desktop/src/store/modules/setting/store.ts:82-93` | 监听 `events.settingUpdated` 后直接消费 `event.payload` 执行 `setting.$patch({ ...payload, hydrated: true })` 并递增 `refreshRevision`，仅在 `payload` 缺失时回退调用 `setting.refresh()`。 |
| 剪贴板早缩图（clipboard early-shrink） | 完好保留 | `apps/desktop/src-tauri/src/desktop/clipboard/windows_image.rs:10-13,116-140,163-187`；`apps/desktop/src/injected/browser/drop-transfer.ts:34-35,146-188` | Rust 侧对 `> 2 MiB` PNG 及 DIB/DIBV5 均缩放至最长边 `2560px` 并转 JPEG（质量 `85`），像素上限 `3840 * 2160 * 2`；前端粘贴非文件匹配图片同样执行 `compactPastedImage`（最长边 `2560px`，JPEG 质量 `0.88`）。 |
| 前端日志批量落盘 | 完好保留 | `apps/desktop/src/utils/logger.ts:78-115`；`apps/desktop/src-tauri/src/logger/mod.rs:343-356`；`apps/desktop/src-tauri/src/bridge/system_os/logs.rs:27-41` | 按 `FLUSH_DELAY_MS = 120` 或 `FLUSH_MAX_ENTRIES = 200` 批量合并为单次 `logFrontendBatch` IPC，后端拼成单个 `String` 一次推入 `FRONTDESK_WRITER`（`tracing_appender::non_blocking`）。 |
| 二进制 IPC 通道 | 完好保留 | `apps/desktop/src-tauri/src/bridge/drop.rs:11-17`；`apps/desktop/src-tauri/src/bridge/clipboard.rs:52-55`；`apps/desktop/src/ipc/binary.ts:15-33` | `read_dropped_file_bytes` 与 `read_clipboard_paste_image` 均直接返回 `tauri::ipc::Response` 原始字节，避免 Base64/JSON 数组序列化膨胀。 |

---

## 2. Desktop Rust IPC 与宿主热路径

### 2.1 `logger/` 与 `bridge/system_os/logs.rs`
- **每条写入强制 `flush()`**：`apps/desktop/src-tauri/src/logger/mod.rs:177-189` 中 `SizeRotatingWriter::write_and_rotate` 在持有 `state` 锁期间每次写入都执行 `let _ = f.flush();`（`183` 行）。虽然外层套了 `tracing_appender::non_blocking`，但高日志量下每次 batch/记录都会触发底层 flush 系统调用。
- **前端批量日志逐条走 stdout `log::*`**：`log_frontend_batch`（`logger/mod.rs:348-351`）对批次内每条记录仍调用 `emit_frontend_stdout`，在 `RUST_LOG=info` 或 debug 下会逐条触发 `tracing_subscriber` stdout 层格式化与锁竞争。
- **`read_run_logs` 在 async 命令线程执行同步文件 I/O**：`bridge/system_os/logs.rs:245-302` 为 `async fn`，但直接同步调用 `read_service_log_lines`（`291`）、`read_tail(&frontend, ...)`（`292`）、`read_tail(&desktop, ...)`（`293`）以及 `plugin::watch::list`（`266`），未像 `read_service_logs`（`191`）那样包裹 `spawn_blocking`。
- **`read_tail` 循环内 `try_clone()` 与逐行解码**：`bridge/system_os/logs.rs:318-359` 若初始 64 KiB 窗口不足 `max_lines`（例如后端日志含大量被过滤的 `frontend:` 行或超长单行），每次扩窗都会 `seek` + `file.try_clone()` + `BufReader::new` 并丢弃重读之前已读的全部字节。

### 2.2 `desktop/drop/`（**Drop Grant**）
- **单文件上限 32 MiB 整包入内存 + 并发 `Promise.all`**：
  - `apps/desktop/src-tauri/src/desktop/drop/reader.rs:5,84-95` 定义 `DROP_READ_LIMIT = 32 * 1024 * 1024`，通过 `Vec::with_capacity` + `read_to_end` 将整个文件一次性读入内存，再经 `tauri::ipc::Response::new(bytes)`（`desktop/drop/mod.rs:60`）跨进程返回。
  - 前端 `apps/desktop/src/injected/browser/drop.ts:40-79` 对多图拖放使用 `Promise.all(reads)` 无并发上限同时调用 `read_dropped_file_bytes`，多张接近 32 MiB 的大图拖放可能瞬时形成数百 MB 峰值内存（Rust `Vec<u8>` + IPC 传输缓冲 + JS `Uint8Array`/`File`）。
- **无授权探测轮询阻塞 2s**：`desktop/drop/grant.rs:14-15,200-217` 中 `consume_dropped_path_waiting_until` 以 `50ms` 步长在 `spawn_blocking` 线程内 `std::thread::sleep` 轮询最长 `2s`。代码注释已标注该取舍，但若出现异常路径或重复未授权调用，会占住 blocking pool 线程。
- **锁外 I/O 已正确拆分**：`prepare_grants`（`grant.rs:27-51`）在锁外完成 `dunce::canonicalize`、`is_file()` 与 `grant_identity`，仅短时间持锁插入（`155-162`），上限 `DROP_GRANT_MAX_ENTRIES = 256`、`TTL = 30s`（`7-8`）。

### 2.3 `desktop/clipboard/`（**Protected Clipboard**）
- **Windows 剪贴板图片全量拷贝后才判断/缩放**：`desktop/clipboard/windows_image.rs:21-59` 中 `read_clipboard_image_bytes` 对 `PNG`/`CF_DIB`/`CF_DIBV5` 先 `GlobalLock` + `to_vec()` 全量拷贝原始剪贴板字节，随后在 `decode_paste_dib` / `decode_paste_png` 中检查 `PASTE_IMAGE_MAX_PIXELS`。对超大 PNG（`> 2 MiB`）还要先 `into_dimensions()` 再重新创建 `ImageReader` 解码（`95-113`），存在双次头部解析开销。
- **Windows 剪贴板监听线程每次 `WM_CLIPBOARDUPDATE` 广播**：`desktop/clipboard/windows_fs_listener.rs:177-190` 收到任何剪贴板变化都执行 `native_image_state_blocking()` 并 `ClipboardImageState(state).emit(&app)` 广播给所有前端 webview，未对连续相同布尔状态做去重（若用户在其他应用中频繁复制文本，每次都会触发跨 webview IPC 事件）。
- **Protected Clipboard 锁粒度**：`desktop/clipboard/text.rs:64-83,85-100` 在 `read_text` 和 `write_text_async` 中持 `clipboard_state` 互斥锁期间执行 `arboard::Clipboard::new()` / `get_text()` / `set_text()` 等系统剪贴板阻塞 I/O。`PROTECTED_LIMIT = 32`（`3` 行），线性查找开销可忽略。

### 2.4 `desktop/remote/`（**Remote Host Bridge**）与 **Setting Transaction**
- **Remote Host Bridge**：
  - `apps/desktop/src-tauri/src/desktop/remote/rpc.rs:127-140` 复用单例 `reqwest::Client`（`no_proxy` + 禁重定向），避免每次 RPC 建 TLS/连接池。
  - `rpc.rs:58-64` 超时分档：`GET` 核心查询 `60s`，其余 `GET` `10s`，`POST /api/tauri/remote/core/install` `30s`，其余写操作 `600s`（长时间挂起请求可能占住等待链路）。
  - `rpc.rs:193-197` 将上游响应全量 `response.bytes().await` 后再 `serde_json::from_slice`。对白名单内 JSON 管理接口可接受，无流式大包风险。
  - `desktop/remote/mod.rs:69-70,103-104` 每次切入远端或弹窗切回本机都会调用 `app.add_capability(capability.to_string())`，按 `{label}-{port}` 构造动态 **Remote Shell Capability**。
- **Setting Transaction**：
  - `apps/desktop/src-tauri/src/config/transaction.rs:75-145` 实现两阶段提交（先 `stage_diff`、再 `apply_resources`、失败先 `rollback_diff` 后 `rollback_resources`、全部成功后才 `emit`）。
  - `bridge/config.rs:158-206,272,305,347,370,456,490` 全部通过 `cli::with_cli_sync`（**CLI Sync Scope**）串行化。`update_app_config`（`158`）在 `async fn` 内直接同步调用 `cli::with_cli_sync`（未包裹 `spawn_blocking`），当 `sync_cli = true` 且涉及磁盘 shim/PATH 同步时，会在 async worker 线程上执行阻塞操作。

---

## 3. Remote Gateway 与 Remote Machine 运行期开销

### 3.1 **Remote Gateway** 代理转发与缓冲
- **禁用 HTTP Keep-Alive 连接池（`agent: false`）**：
  - `packages/builtin-plugin-remote/src/host/service/gateway/forward.ts:25-32` 与 `upgrade.ts:93-100` 均显式传入 `agent: false`。每个代理请求都向上游 **Harness Core** 新建 TCP 连接并经历三次握手/挥手与 `TIME_WAIT` 端口消耗，高频轮询或资源并发加载时在 Windows 上尤为明显。
- **响应压缩与缓冲**：
  - `forward.ts:104-105,128-132,149-185` 仅对 `source !== 'loopback'` 启用压缩（阈值 `COMPRESS_MIN_BYTES = 1024`，见 `gateway/state.ts:16`）。未知长度响应走 `pipeBuffered`，在达到 `1024` 字节前缓存 `chunks` 后立即切换流式压缩或透传，内存上界受控。
  - **WebSocket 升级转发**：`upgrade.ts:128-145` 握手完成后直接双向 `socket.pipe(upstreamSocket)` / `upstreamSocket.pipe(socket)`，无应用层整帧缓冲；但铸造 cookie 期间注册 `guardUpgradeSocket`（`44-54`）防止半开 fd 泄漏。
- **默认超时配置**：`gateway/state.ts:26-32`：`shortTimeoutMs = 30s`、`longTimeoutMs = 300s`（所有非 GET/HEAD/OPTIONS 写请求）、`mintTimeoutMs = 10s`、`tokenTimeoutMs = 10s`。
- **事件广播拷贝**：`gateway/state.ts:123` 每次 `emit` 都对 `subscribers` 执行 `[...subscribers]` 快照拷贝，订阅者少时开销极低。

### 3.2 轮询、心跳与重连循环
- **Cloudflared 隧道健康探测**：`packages/builtin-plugin-remote/src/host/service/tunnel.ts:26-36,461-469` 每 `HEALTH_PROBE_INTERVAL_MS = 30_000`（超时 `5s`）探测一次；失败达 `3` 次降级，达 `10` 次触发重建；重建退避 `[1s, 2s, 4s, 8s, 16s]`（`28` 行），判定假死后不设上限持续以 `16s` 间隔重建（`431-433`）。
- **Remote Machine 重连退避**：`packages/builtin-plugin-remote/src/host/service/machine/reconnect.ts:63-88` 采用指数退避 `Math.min(initial * 2^(attempt-1), max)` 并受 `reconnectMaxAttempts` 与 **Machine Generation**（`93,104,117`）守卫，不会产生孤儿重试。
- **Remote 前端轮询**：`packages/builtin-plugin-remote/src/client/register/poll.ts:7-29` 使用 `1500ms` `controller.interval`，仅在 `accessInFlight()`（`busy` 或 `tunnel.state === 'starting'`）、`machinesInFlight()`（`busy` 或处于 `connecting`/`reconnecting`/`testing`）或 `store.sync.applying` 时发请求，空闲态零网络开销。

---

## 4. 前端与内置插件热路径

### 4.1 定时器与常驻轮询汇总

| 模块 | 位置 | 周期 / 超时 | 触发条件 |
| --- | --- | --- | --- |
| `plugin-tauri` archive 监听 | `packages/builtin-plugin-tauri/src/host/service/archive.ts:7,20-21` | `1000ms` `setInterval` | 活跃 SSE 连接存在期间常驻；同时已监听 `domain/changed` 事件，属于事件+轮询双保险。 |
| `plugin-tauri` archive SSE 保活 | `packages/builtin-plugin-tauri/src/host/server/routes/archive.events.get.ts:7,17-19` | `25000ms` `setInterval` | 每条打开的 archive SSE 连接发送一次 `keepalive` 注释。 |
| `plugin-remote` 前端状态轮询 | `packages/builtin-plugin-remote/src/client/register/poll.ts:7,21-28` | `1500ms` `interval` | 仅在 `busy`/`starting`/`connecting`/`reconnecting`/`testing`/`sync.applying` 期间发起 RPC。 |
| `plugin-remote` 隧道探测 | `packages/builtin-plugin-remote/src/host/service/tunnel.ts:30,465-467` | `30000ms` `setInterval` | 隧道启用且有 `metricsAddress` 时。 |
| `desktop` 前端日志 flush | `apps/desktop/src/utils/logger.ts:79-80,113` | `120ms` debounce / 200 条 | 有日志写入时；空闲时无定时器。 |
| `desktop` plugin-boot 监听 | `apps/desktop/src/injected/plugin-boot/index.ts:16-19,142-149` | `1000ms` `setInterval`（最长 `120s`） | 启动期检测失败卡片，`MutationObserver` 节流 `150ms`，就绪或超时后停止。 |
| `desktop` macOS 窗口同步兜底 | `apps/desktop/src/hooks/use-darwin-window.ts:117-118` | `300ms` `setInterval`（最长 `6s`） | 仅 macOS。 |

### 4.2 事件扇出与状态失效
- **`setting-updated` 失效扇出**：`apps/desktop/src/hooks/use-invalidate-on-setting-updated.ts:15-21` 被 `use-backup.ts:49`、`use-core-queries.ts:35-39`（4 个 key：`cores`/`coreAsar`/`dependenciesRoot`/`cleanupPreview`）、`use-data-dir.ts:70-71`（2 个 key）、`use-profile-config.ts:37` 共计 8 处订阅。每次设置变更（包括 `zoom`、`closeAction` 等与核心/备份/数据目录无关的字段）都会无条件触发上述全部 8 个 React Query 查询失效重拉，放大了后端 IPC 并发读。
- **剪贴板状态变更事件**：Windows 下 `WM_CLIPBOARDUPDATE` 每次触发都无条件广播 `clipboard-image-state`（见 2.3），即使图片存在布尔值未变。

### 4.3 列表与日志渲染
- **`Logs` 组件**：`apps/desktop/src/components/logs.tsx:26-53` 默认 `limit = 100`，`logs.slice(-limit).map(...)` 渲染规模受控，但：
  - 使用 ``key={`${line}-${index}`}``（`43` 行）：日志滚动挤出旧行导致 `index` 偏移时，所有可见行 key 全部失效并触发整列表 DOM 重建。
  - 每行渲染期直接调用 `formatLogLine(line)`，无 memoization。
- **其他拖拽/滚动热路径已做 rAF 合批**：`apps/desktop/src/injected/browser/drop.ts:169-187`（sidebar 指针拖拽 `elementFromPoint`）、`apps/desktop/src/injected/browser/guest-element.ts:140`、`packages/builtin-plugin-tauri/src/client/register/sidebar-fullwindow.ts:339`、`style.ts:31`、`packages/builtin-plugin-ui/src/client/hooks/use-anchored-position.ts:124-126`、`obstructions.ts:87` 均已合批到 `requestAnimationFrame`。

---

## 5. 剩余/新引入瓶颈汇总（优先级排序）

1. **P1 — `setting-updated` 无差别失效 8 个查询**：`use-invalidate-on-setting-updated.ts` 不按变更字段过滤，改缩放/关闭行为等高频操作会触发核心列表、备份、数据目录、档案全量重拉。
2. **P1 — **Remote Gateway** `agent: false` 禁连接复用**：`gateway/forward.ts:31` 与 `upgrade.ts:99` 每次请求新建 TCP 连接，高并发资源或高频轮询场景存在连接建立与端口 `TIME_WAIT` 开销。
3. **P2 — `SizeRotatingWriter` 每写必 `flush()` + `log_frontend_batch` 逐条 stdout**：`logger/mod.rs:183,348-351` 在高日志输出时放大系统调用和 `tracing` 锁竞争。
4. **P2 — 多图拖放 `Promise.all` 无并发上限（单文件最高 32 MiB）**：`injected/browser/drop.ts:40-79` + `desktop/drop/reader.rs:5` 并发读取多张大图时瞬时内存峰值偏高。
5. **P2 — Windows `WM_CLIPBOARDUPDATE` 未去重广播 + 大 PNG 重复读取头信息**：`windows_fs_listener.rs:182-186` 与 `windows_image.rs:95-113`。
6. **P2 — `read_run_logs` 与 `update_app_config`（`sync_cli = true`）在 async 命令中同步阻塞**：`bridge/system_os/logs.rs:291-293`、`bridge/config.rs:158`。
7. **P3 — `archive.ts` 1s `setInterval` 轮询与 `domain/changed` 双轨并行**：`packages/builtin-plugin-tauri/src/host/service/archive.ts:20-21`。
8. **P3 — `Logs` 组件动态拼接 `line-index` 作为 React key**：`apps/desktop/src/components/logs.tsx:43` 滚动追加时导致全量重挂。

---

## 6. 需 Windows 真机 Profiling 验证的场景清单

以下场景无法由静态代码分析得出真实耗时，需在 Windows + WebView2 实机上采数（如 ETW/WPA、Performance Monitor、WebView2 DevTools Performance/Memory）：

1. **大文件/多图 **Drop Grant** 拖放**：连续拖入 5~10 张 10~30 MiB PNG，采集 Rust 进程与 WebView2 渲染进程 RSS 峰值、`read_dropped_file_bytes` IPC 端到端耗时、以及 OneDrive 云占位符文件水合（`FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`）时的签发/读取阻塞时长。
2. **Windows 剪贴板高频变更与大图粘贴**：在其他应用高频复制纯文本时，观察 `clipboard-change-listener` 线程 CPU 与 `WM_CLIPBOARDUPDATE` 广播对主 UI 的干扰；粘贴 4K/8K 截图（DIBV5 与 `>2 MiB` PNG）测量 `GlobalLock` 拷贝、解码与 JPEG 编码总耗时。
3. **连续触发 `setting-updated`（如快捷键连续缩放 `zoom_factor`）**：抓包/打点统计 8 个 React Query 失效后触发的并发 IPC 数量与设置页/主窗帧时间抖动。
4. **Remote Gateway 高并发资源加载与长连接 WS**：对比 `agent: false` 与 Keep-Alive Agent 下的本机回环 TCP 建连延迟、`TIME_WAIT` 端口数与吞吐。
5. **高日志吞吐（启动期/长会话）**：采集 `desktop.log` / `desktop.frontdesk.log` 写入时的磁盘 IOPS、`SizeRotatingWriter` `flush()` 耗时及 `read_run_logs` 触发时的 async runtime 阻塞毛刺。

---

UNVERIFIED / GAPS:
- 未在 Windows 真机运行任何基准测试或 ETW/WebView2 Profiling，本文所有结论均来自静态源码核验，不含运行时耗时数据。
- `packages/builtin-plugin-model`、`packages/builtin-plugin-notification`、`packages/builtin-plugin-extension`、`packages/builtin-plugin-archive` 已通过 `git grep` 扫描定时器与轮询（均未发现常驻 `setInterval`），但未逐文件深读其全部 UI 组件渲染树。
