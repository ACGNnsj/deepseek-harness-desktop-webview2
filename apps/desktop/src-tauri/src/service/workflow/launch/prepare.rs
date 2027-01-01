use super::*;

pub async fn configure_harness_heap(
    workflow: &WorkflowServices,
    node_abs: &Path,
    configured: Option<u32>,
    envs: &mut HashMap<String, String>,
) -> Option<u32> {
    // 先问运行时自己：运行时 V8 的上限笼会把超出的请求静默钳住，不问就会把
    // 「已下发 15000」当成「已生效 15000」（issue #1631）。
    let runtime_cap = super::super::runtime::runtime_heap_cap(workflow, node_abs).await;
    let inherited_heap_mb = super::super::heap::node_options_heap_limit_mb();
    let inherited_heap_flags = super::super::heap::node_options_has_heap_flags_env();
    let requested_heap_mb = super::super::heap::resolve_heap_limit_mb(
        configured,
        inherited_heap_flags,
        super::super::heap::physical_memory_mb(),
    );
    let (heap_mb, runtime_clamped) =
        super::super::heap::clamp_launch_request(requested_heap_mb, inherited_heap_mb, runtime_cap);
    // 命令行 `--max-old-space-size` 压得住 NODE_OPTIONS 里的同名 flag，却压不住
    // `--max-old-space-size-percentage`（V8 实测：只写 percentage 时命令行上限被
    // 完全无视）。既然这次要显式下发用户设置，就把继承来的堆 flag 从子进程环境里
    // 摘掉——只删堆相关项，`--require` 等其余选项原样保留；否则「已设置 16384」
    // 仍可能是一句谎话。
    if super::super::heap::heap_option_arg(heap_mb).is_some()
        && let Some(node_options) = std::env::var_os("NODE_OPTIONS")
            .and_then(|value| value.into_string().ok())
        && super::super::heap::node_options_has_heap_flags(&node_options)
    {
        let stripped = super::super::heap::node_options_without_heap_flags(&node_options);
        log::info!(
            "Dropped inherited heap flags from NODE_OPTIONS for the Harness process (kept={:?})",
            stripped
        );
        envs.insert("NODE_OPTIONS".to_string(), stripped.unwrap_or_default());
    }
    // 提示里说的上限必须与进程真正拿到的上限一致，否则用户会看到「已设置 8192
    // 还提示 8192」这种自相矛盾的诊断（详见 heap.rs 的优先级说明）。
    match super::super::heap::effective_limit_mb(heap_mb, inherited_heap_mb) {
        Some(mb) => log::info!(
            "Starting Harness process with effective heap limit {mb} MB (requested={requested_heap_mb:?}, runtime_cap={:?}, runtime_enforced={:?}, runtime_clamped={runtime_clamped}, configured={:?}, inherited_from_node_options={:?})",
            runtime_cap.map(|cap| cap.max_request_mb),
            runtime_cap.map(|cap| cap.enforced_mb),
            configured,
            inherited_heap_mb
        ),
        None if inherited_heap_flags => log::info!(
            "Starting Harness process with the heap limit inherited from NODE_OPTIONS (configured={configured:?})"
        ),
        None => log::info!(
            "Starting Harness process with the Node default heap limit (configured={configured:?}, inherited_from_node_options={:?})",
            inherited_heap_mb
        ),
    }
    heap_mb
}


pub struct LaunchPlan {
    pub(super) setting: config::Setting,
    pub(super) ctx: ProfileCtx,
    pub(super) dsh_binary: PathBuf,
    pub(super) core_dir: PathBuf,
    /// 仅本地核心生效时的包目录，用于补齐 pnpm 隔离布局的 native binding 解析路径。
    pub(super) local_core_dir: Option<PathBuf>,
    pub(super) profile_root: PathBuf,
    pub(super) dsh_home: PathBuf,
    pub(super) base: PathBuf,
    pub(super) bin_dir: PathBuf,
    pub(super) pnpm_root: PathBuf,
    pub(super) pnpm_binary: PathBuf,
    pub(super) pid_path: PathBuf,
    pub(super) resources: Option<PathBuf>,
    pub(super) git_dir: Option<PathBuf>,
    pub(super) user_pnpm: Option<PathBuf>,
    /// 本次启动的活动核心版本；内置插件补丁层按它决定默认启停。
    pub(super) core_version: Option<String>,
    /// 用户配置期望监听的端口；实际端口可能因占用而自动避让，认领时仍按此值比较配置。
    pub(super) requested_port: u16,
}

/// 端口释放等待上限：刚结束/清扫过上个会话的残留 dsh 进程后，TCP 端口释放
/// 存在短暂滞后（taskkill 返回 ≠ 端口已可复用）。等待窗口内端口回落为空闲则

/// 是否给 Harness 进程注入原生桥（`--require asar-native.cjs`）。
///
/// Linux 上无论核心来自归档还是普通目录都要注入 sharp 护栏（issue #1641）：Electron
/// 可执行文件导出的系统 GLib 会抢在 libvips 自带的那份之前解析 `g_object_*`，断言刷屏
/// 后 SIGTRAP 杀掉整个 Harness，而本地核心下 `argv[1]` 不含 `.asar`，旧判定让护栏整体
/// 不加载。
pub fn needs_native_bridge(dsh_binary: &Path) -> bool {
    cfg!(target_os = "linux") || config::asar_ancestor(dsh_binary).is_some()
}

pub fn build_harness_args(
    dsh_binary: &Path,
    profile: &str,
    patch: Option<&Path>,
    port: u16,
    heap_mb: Option<u32>,
    report_path: &Path,
    use_system_ca: bool,
) -> Vec<OsString> {
    let mut args = Vec::with_capacity(13);
    args.extend(super::super::heap::heap_option_arg(heap_mb));
    let mut directory = OsString::from("--report-directory=");
    directory.push(report_path.parent().unwrap_or(Path::new(".")));
    let mut filename = OsString::from("--report-filename=");
    filename.push(report_path.file_name().unwrap_or_default());
    args.extend([
        OsString::from("--report-on-fatalerror"),
        directory,
        filename,
    ]);
    let carrier = profile == crate::service::profile::DESKTOP_PROFILE
        || config::asar_ancestor(dsh_binary).is_some();
    if carrier {
        args.extend(crate::service::profile::carrier_node_args(
            profile == crate::service::profile::DESKTOP_PROFILE,
        ));
    }
    args.extend([
        dsh_binary.as_os_str().to_os_string(),
        OsString::from("--profile"),
        OsString::from(profile),
    ]);
    if let Some(patch) = patch {
        args.push(OsString::from("--patch"));
        args.push(patch.as_os_str().to_os_string());
    }
    args.extend([
        OsString::from("--port"),
        OsString::from(port.to_string()),
        OsString::from("--no-open"),
    ]);
    if use_system_ca {
        let script = args
            .iter()
            .position(|arg| arg.as_os_str() == dsh_binary.as_os_str())
            .unwrap_or(3);
        args.insert(script, OsString::from(SYSTEM_CA_FLAG));
    }
    args
}

pub const SYSTEM_CA_FLAG: &str = "--use-system-ca";

/// issue #1530：核心 Node 自带 CA bundle，不认系统/代理信任库，TLS 中间人代理下
/// `fetch` / undici 一律 `UNABLE_TO_VERIFY_LEAF_SIGNATURE`，远程插件查 release、
/// 下载 cloudflared 全挂；桌面 Rust 侧读系统信任库所以看起来一切正常。
///
/// flag 走命令行而非 `NODE_OPTIONS`：后者会被堆逻辑改写并可能被用户自带的
/// `--require` 抢先，命令行在 Node 的选项解析里更靠前。Node < 22.15 不认识这个
/// flag，只能降级为不注入（此时核心保持原行为，不会因为未知参数启动失败）。
///
/// 门槛本身只有一处定义：[`config::proxy::node_supports_system_ca`]。它只防“炸”
/// （运行时不认这个开关 → Node 以 "bad option" 退出 → 核心起不来），**不保证**给了
/// 开关就有效果：认得开关与开关在本平台生效是两件事（Node 23.8 认得，但只有
/// Windows 与 macOS 接上了实现）。
pub fn should_use_system_ca(node: &Path, node_version: Option<&str>) -> bool {
    if inherited_has_system_ca_flag() {
        log::info!("--use-system-ca is already supplied through NODE_OPTIONS, not adding it again");
        return false;
    }
    if !system_ca_supported(node_version) {
        log::info!(
            "Skipping --use-system-ca for the Harness process: runtime {} reports node {node_version:?} (the runtime does not know this switch)",
            node.display()
        );
        return false;
    }
    log::info!(
        "Using the system trust store for the Harness process (--use-system-ca, runtime={})",
        node.display()
    );
    true
}

/// 运行时是否认识 `--use-system-ca`；版本未知时按“不认识”处理（不注入）。
///
/// 门槛与 CLI shim、插件安装子进程共用一份：[`config::proxy::node_supports_system_ca`]。
pub fn system_ca_supported(node_version: Option<&str>) -> bool {
    node_version.is_some_and(config::proxy::node_supports_system_ca)
}

pub fn inherited_has_system_ca_flag() -> bool {
    std::env::var("NODE_OPTIONS").is_ok_and(|options| node_options_has_system_ca_flag(&options))
}

/// 该 flag 没有取值形式，因此只认整词相等，`--use-system-ca-xxx` 不算。
pub fn node_options_has_system_ca_flag(node_options: &str) -> bool {
    node_options
        .split_whitespace()
        .any(|token| token.trim_matches(['"', '\'']) == SYSTEM_CA_FLAG)
}

/// 从起始端口向上查找第一个空闲端口，绝不结束未知的端口占用进程。
pub fn find_available_port(
    ctx: &ProfileCtx,
    start: u16,
    dsh_binary: &Path,
) -> Result<u16, String> {
    find_available_port_by(start, |port| prepare_port(ctx, dsh_binary, port).map(|free| !free))
}

pub fn prepare_port(ctx: &ProfileCtx, dsh_binary: &Path, port: u16) -> Result<bool, String> {
    if !super::super::utils::is_port_in_use(port) {
        return Ok(true);
    }
    #[cfg(windows)]
    {
        super::super::process::reclaim_orphan_port(ctx, dsh_binary, port)
    }
    #[cfg(not(windows))]
    {
        let _ = dsh_binary;
        let _ = ctx;
        log::warn!(
            "PORT_OWNER: port={port} pid={:?} ownership=unknown",
            super::super::sweep::port_owner_pid(port)
        );
        Ok(false)
    }
}

/// 按调用方提供的占用判定查找第一个空闲端口。
///
/// 将扫描决策与真实套接字状态分离，使单测能确定性验证递增与溢出，不在函数
/// 返回后再次探测系统端口；后者存在不可消除的 TOCTOU，任何端口段都可能被
/// 其他进程在两次探测之间占用。
pub fn find_available_port_by(
    start: u16,
    mut is_in_use: impl FnMut(u16) -> Result<bool, String>,
) -> Result<u16, String> {
    let mut port = start;
    loop {
        if !is_in_use(port)? {
            return Ok(port);
        }
        log::warn!("Port {port} is occupied, trying the next port");
        port = port.checked_add(1).ok_or_else(|| {
            "PORT_EXHAUSTED: no available TCP port after the configured port".to_string()
        })?;
    }
}

/// 启动时端口自愈决策（纯函数，便于单测）。
///
/// 自动避让递增（配置端口被占 → 逐级顶高）遗留的非默认端口只在回落目标
/// （用户手动端口或默认端口）空闲时才回落；回落目标被占则维持当前端口，
/// 留给 `find_available_port` 逐级递增。用户手动设置的端口经 `manual_port`
/// 记录，回落目标即用户值；从未手动设置时回落目标是默认端口（3080/3081）。
/// 返回值与 `configured` 相同表示无需自愈。
pub fn resolve_heal_port(configured: u16, heal_target: u16, heal_target_free: bool) -> u16 {
    if configured != heal_target && heal_target_free {
        heal_target
    } else {
        configured
    }
}

/// Windows RedirectionGuard(448)：安装器/更新器把强制执行策略带进进程树后，普通
/// 用户创建的 junction 一律不可读（os error 448，Node 侧映射为 -4094）。core.asar
/// 本身可读时旧的「入口缺失才探测」路径根本不触发，插件核对会一路失败；因此在任何
/// 启动/安装动作之前探测一次，命中即转交 explorer 重拉，脱离被污染的进程树。标记
/// 文件与进程内互斥负责防死循环；只有干净上下文才清掉上一次留下的标记。
#[cfg(windows)]
pub fn escape_inherited_redirection_guard(
    app_handle: &crate::AppHandle,
) -> Result<(), String> {
    if super::super::redirection_trust_enforced() {
        log::warn!(
            "RedirectionGuard(448) is enforced in this process, relaunching via explorer before startup checks"
        );
        // 交接标记必须留给接替进程读取：并发入口可能在本进程退出的窗口内再次进入
        // 这里，无条件清理会让仍被强制的接替进程找不到标记而再次重拉。
        return relaunch_via_shell_escape(app_handle);
    }
    let _ = std::fs::remove_file(relaunch_marker_path(app_handle));
    Ok(())
}

#[cfg(not(windows))]
pub fn escape_inherited_redirection_guard(
    _app_handle: &crate::AppHandle,
) -> Result<(), String> {
    Ok(())
}


pub fn prepend_env_path(envs: &mut HashMap<String, String>, dir: &Path) -> Result<(), String> {
    let mut paths = vec![dir.to_path_buf()];
    if let Some(existing) = envs.get("PATH") {
        paths.extend(std::env::split_paths(existing));
    } else if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    let joined = std::env::join_paths(paths)
        .map_err(|error| format!("HARNESS_ENV_PATH_INVALID: {error}"))?;
    envs.insert("PATH".to_string(), joined.to_string_lossy().into_owned());
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    // nosemgrep
    reason = "launch environment setup needs resolved toolchain paths, profile, settings, and notifications"
)]
// nosemgrep
pub struct PnpmPaths {
    pub root: PathBuf,
    pub binary: PathBuf,
}

pub async fn configure_launch_environment(
    plugin: &PluginServices,
    node_abs: &Path,
    bin_dir: PathBuf,
    git_dir: Option<PathBuf>,
    user_pnpm: Option<PathBuf>,
    active_profile: &str,
    profile_root: &Path,
    pnpm: PnpmPaths,
    core_version: Option<String>,
    proxy_url: &str,
    notifications: &Arc<OnceLock<crate::AppHandle>>,
    envs: &mut HashMap<String, String>,
) -> Result<(), String> {
    let PnpmPaths { root: pnpm_root, binary: pnpm_binary } = pnpm;
    // 扩展 PATH，让 dsh 及其子进程能找到 node 与桌面端自动配置的 Git；Windows
    // 上再注入 Git Bash 的 bin 目录：persistent bash（--noprofile --norc）不执行
    // profile 脚本、PATH
    // 完全继承服务进程，若不含 Git 的 usr/bin，ls/sed/find 等 coreutils 全会
    // `command not found`（MSYS 运行时在部分环境下不会自动补 /usr/bin）。
    // 前置应用自身的 shim 目录，使市场（dsh-market）及其子进程通过名字解析的
    // `pnpm`/`dsh` 都命中桌面端 shim，从而受桌面端 pnpm 选版策略管辖
    // （轻量缓解，issue #69 系列）。
    if let Some(node_dir) = node_abs.parent()
        && let Some(existing_path) = std::env::var_os("PATH")
    {
        let git_dirs = win_inspector::git_bash_bin_dirs();
        // 只打印注入的前缀目录，完整 PATH 太长会刷屏
        for dir in &git_dirs {
            log::debug!("harness service PATH prepend: {}", dir.to_string_lossy());
        }
        let mut paths = vec![bin_dir.clone()];
        paths.push(node_dir.to_path_buf());
        if let Some(git_dir) = git_dir {
            log::debug!(
                "harness service Git PATH prepend: {}",
                git_dir.to_string_lossy()
            );
            paths.push(git_dir);
        }
        paths.extend(git_dirs);
        paths.extend(std::env::split_paths(&existing_path));
        if let Ok(new_path) = std::env::join_paths(paths) {
            envs.insert("PATH".to_string(), new_path.to_string_lossy().into_owned());
        }
    }

    // GUI 进程可能启动在 pnpm 安装之前，继承的 PATH 因而没有 npm 全局目录。
    // 直接注入探测到的绝对路径，避免 dsh-market 的 pnpm --version 落到自身 shim
    // 后又因 PATH 看不到真正的 pnpm（issue #139）。
    if let Some(user_pnpm) = user_pnpm.as_deref() {
        // Unix mise shim 依赖调用路径中的 argv[0]；只做字面绝对化，不能解析
        // `pnpm -> mise` 链接。Windows 仍由同一辅助函数处理连接点与 `\\?\`。
        if let Some(pnpm_value) = crate::service::cli::pnpm_env_value(user_pnpm, &bin_dir) {
            envs.insert("DSH_PNPM".to_string(), pnpm_value);
        }
    }
    if let Some(handle) = notifications.get() {
        crate::service::toolchain::apply_to_env(handle, Some(active_profile), envs);
    }

    // 让市场子进程的 pnpm 与桌面端同一套受控策略（store 主版本感知、避免落到系统
    // homebrew pnpm）。与插件安装路径的 ensure_pnpm 版本感知一致，但启动阶段绝不
    // 触发下载；捆绑版未安装或与 store 不匹配时不注入（交由用户 pnpm）。探测被正常
    // 安装占住或探针自身失败只告警，只有进程清理未确认才终止启动。
    let services_state = notifications.get().map(|handle| ensure_services(handle));
    let pnpm_version_cache = services_state
        .as_ref()
        .map(|state| state.caches.pnpm_version_cache.as_ref());
    let cache_file = notifications.get().map(config::pnpm_version_cache_path);
    match crate::service::plugin::harness_prefer_bundled_pnpm_from(
        plugin,
        pnpm_version_cache,
        cache_file.as_deref(),
        profile_root,
        &pnpm_root,
        &pnpm_binary,
        user_pnpm.as_deref(),
        node_abs,
        &bin_dir,
    )
    .await
    {
        Ok(true) => {
            envs.insert("DSH_PREFER_BUNDLED_PNPM".to_string(), "1".to_string());
            // apply_to_env 可能把用户 pnpm 包装器目录排到应用 bin 之前；按名启动的
            // pnpm 必须先命中读取该标记的内部 shim，才能执行与 store 检查一致的捆绑版。
            if let Some(handle) = notifications.get() {
                match crate::service::cli::ensure_internal_pnpm_shims(handle) {
                    Ok(dir) => prepend_env_path(envs, &dir)?,
                    Err(error) => {
                        envs.remove("DSH_PREFER_BUNDLED_PNPM");
                        return Err(format!("INTERNAL_PNPM_SHIM_UNAVAILABLE: {error}"));
                    }
                }
            }
        }
        Ok(false) => {}
        Err(e) if crate::service::plugin::is_process_cleanup_failure(&e) => {
            log::error!("prefer bundled pnpm blocked by unconfirmed process cleanup: {e}");
            return Err(e);
        }
        Err(e) => log::warn!("prefer bundled pnpm probe failed, keeping user pnpm: {e}"),
    }

    // 桌面端代理设置（issue #110）：核心（dsh-http-proxy）在启动时读
    // `http_proxy` / `https_proxy` / `no_proxy` 发布代理策略，再给**它自己** spawn
    // 的子进程补 `NODE_USE_ENV_PROXY`；桌面端 spawn 的这个服务进程不在那条链路上，
    // 必须显式下发，否则配置页的代理只作用于桌面端自身的下载与更新请求。
    // 最佳努力：空值返回空 map，不覆盖用户已有的同名环境变量。
    for (key, value) in config::proxy::proxy_child_env(proxy_url) {
        envs.entry(key).or_insert(value);
    }

    envs.insert("DSH_TAURI_EMBEDDED".to_string(), "0".to_string());
    envs.insert("DSH_TAURI_DESKTOP".to_string(), "1".to_string());
    if let Some(version) = core_version.as_deref() {
        envs.insert("DSH_TAURI_CORE_VERSION".to_string(), version.to_string());
    }
    Ok(())
}

pub fn configure_appimage_environment(
    envs: &mut HashMap<String, String>,
) -> (Option<OsString>, Vec<&'static str>) {
    // issue #1064 / #1531：AppImage 注入的旧库与 Python 运行时不能泄漏给核心进程及其
    // 拉起的外部应用。Python 两项是覆盖式环境表表达不了的「移除」，只能在 spawn 边界
    // 用 env_remove / 环境块剔除落地，两侧（Unix Command、Windows CreateProcessW）都要覆盖。
    #[cfg(target_os = "linux")]
    let appimage_library_path = crate::utils::child_library_path(
        std::env::var_os("APPDIR").as_deref(),
        std::env::var_os("LD_LIBRARY_PATH").as_deref(),
    );
    #[cfg(not(target_os = "linux"))]
    let appimage_library_path: Option<OsString> = None;
    // 保留的条目直接进覆盖式环境表；需要「移除」的条目只能在 spawn 边界剔除。
    let mut removed_env: Vec<&'static str> = Vec::new();
    let appdir = std::env::var_os("APPDIR");
    for name in ["PYTHONHOME", "PYTHONPATH"] {
        let value = std::env::var_os(name);
        match crate::utils::appimage_python_env(appdir.as_deref(), name, value.as_deref()) {
            Some(Some(kept)) => {
                envs.insert(name.to_string(), kept.to_string_lossy().into_owned());
            }
            Some(None) => removed_env.push(name),
            None => {}
        }
    }
    (appimage_library_path, removed_env)
}

pub async fn reconcile_and_preflight_plugins(
    profile_root: &Path,
    dsh_home: &Path,
    dsh_binary_path: &Path,
    caches: &RuntimeCaches,
    plugin: &PluginServices,
) -> Result<(), String> {
    // 补丁层悬空 insert 预检：手写的 `insert` 条目在包被卸载（市场会拒绝卸载
    // 「仍被用户补丁引用」的插件，用户于是改走手工删依赖 / pnpm remove）或本地
    // `link:` 源被删后仍留在补丁层里，loader 会在 import 时抛 ERR_MODULE_NOT_FOUND，
    // 让整棵插件树加载失败——应用彻底起不来，用户只看到一坨 Node 堆栈。上游契约
    // 是「补丁文件存在却应用不了就大声失败」，这里不改变契约，只把同一结果提前成
    // 一条可操作的错误（哪个文件、哪一行、哪个包），错误页据此给出「移除悬空条目」
    // 的一键恢复。必须在所有插件自愈之后：那些步骤会改变安装状态。
    // 旧版桌面端禁用 bundle 时只写 patch，可能留下「bundle 仍选中但条目全部禁用」的
    // 状态；在插件依赖自愈后修复，避免组合包的 UI 覆盖层继续生效。
    let reconciliation = async {
        let _operation = crate::service::plugin::acquire_operation_lock(plugin).await?;
        let _process = crate::service::plugin::acquire_process_lock(plugin).await?;
        crate::service::plugin::disable::reconcile_disabled_bundles(profile_root)
    }
    .await;
    match reconciliation {
        Ok(repaired) if !repaired.is_empty() => {
            log::info!("reconciled disabled plugin bundles: {}", repaired.join(", "));
        }
        Ok(_) => {}
        Err(e) => log::warn!("reconcile disabled plugin bundles failed: {e}"),
    }
    if let Err(e) = crate::service::plugin::preflight_patch_entries_at(
        profile_root,
        dsh_home,
        Some(dsh_binary_path),
        caches,
    ) {
        log::error!("patch layer entry preflight failed: {e}");
        return Err(e);
    }
    Ok(())
}

pub(super) fn append_node_path(existing: Option<&std::ffi::OsStr>, additions: &[PathBuf]) -> Option<std::ffi::OsString> {
    if additions.is_empty() {
        return None;
    }
    let mut entries: Vec<PathBuf> = existing
        .map(std::env::split_paths)
        .into_iter()
        .flatten()
        .filter(|path| !path.as_os_str().is_empty())
        .collect();
    let mut added = false;
    for path in additions {
        if !entries.contains(path) {
            entries.push(path.clone());
            added = true;
        }
    }
    added.then(|| std::env::join_paths(entries).ok()).flatten()
}
