use super::super::*;

// nosemgrep
pub(super) struct LaunchEnvInput<'a> {
    pub(super) setting: &'a config::Setting,
    pub(super) dsh_home: &'a Path,
    pub(super) node_abs: &'a Path,
    pub(super) plugin: &'a PluginServices,
    pub(super) bin_dir: PathBuf,
    pub(super) git_dir: Option<PathBuf>,
    pub(super) user_pnpm: Option<PathBuf>,
    pub(super) active_profile: &'a str,
    pub(super) profile_root: &'a Path,
    pub(super) pnpm_root: PathBuf,
    pub(super) pnpm_binary: PathBuf,
    pub(super) core_version: Option<String>,
    pub(super) notifications: &'a Arc<OnceLock<crate::AppHandle>>,
}

// 先规范化为绝对路径并用 dunce::canonicalize（std::fs::canonicalize 在 Windows 上
// 返回 `\\?\` verbatim 前缀，cmd.exe 无法启动这种路径，导致 pnpm/dsh shim 报错）。
pub(super) fn resolve_node_abs(notifications: &Arc<OnceLock<crate::AppHandle>>) -> Result<PathBuf, String> {
    let app_handle = notifications
        .get()
        .ok_or("APP_HANDLE_UNAVAILABLE: launch handle was not set")?;
    dunce::canonicalize(crate::service::workflow::node_executable(app_handle)?)
        .map_err(|error| format!("ELECTRON_EXECUTABLE_INVALID: {error}"))
}


pub(super) async fn prepare_launch_env(input: LaunchEnvInput<'_>, envs: &mut HashMap<String, String>) -> Result<(), String> {
    envs.insert(
        "DSH_HOME".to_string(),
        input.dsh_home.to_string_lossy().into_owned(),
    );
    envs.insert("DSH_TELEMETRY_DISABLED".to_string(), "1".to_string());
    // 上游桌面组合读取 `DSH_CLIENT_VERSION` 作为产品埋点的 resource.service.version
    // 与客户端版本元数据（Electron 壳在打包时注入）。Tauri 壳必须显式下发，否则
    // `desktop-product-telemetry` 行会因缺少 serviceVersion 校验失败，依赖它的
    // `product-analytics` 一直停在 pending。
    envs.insert(
        "DSH_CLIENT_VERSION".to_string(),
        env!("CARGO_PKG_VERSION").to_string(),
    );
    envs.insert("NO_COLOR".to_string(), "1".to_string());
    envs.insert("DSH_WEB_PORT".to_string(), input.setting.port.to_string());
    envs.insert(
        "DSH_NODE".to_string(),
        input.node_abs.to_string_lossy().into_owned(),
    );
    // 把「随包 Electron 可执行文件」本身显式交给插件子进程。
    //
    // `DSH_NODE` 的语义是「用 Node 模式跑 dsh 内核的运行时」，它可以被用户自装的核心
    // 换成别的 Node，并不承诺「这是一个可供插件复用的 GUI Electron」。插件若想复用
    // 宿主 Electron 去拉一个透明置顶窗口（桌宠等），只能靠 `DSH_NODE` 反推，且必须自己
    // 摘掉下面那个 `ELECTRON_RUN_AS_NODE=1`，既不可靠也容易踩坑。
    //
    // `DSH_ELECTRON_PATH` 专门表达这件事：值就是桌面端自己启动 GUI 的同一个二进制，
    // 插件拉起窗口时直接用它、并自行移除 `ELECTRON_RUN_AS_NODE` 即可。与 `DSH_NODE`
    // 同源（同一个 `node_executable` 结果），不引入第二套路径解析。
    envs.insert(
        "DSH_ELECTRON_PATH".to_string(),
        input.node_abs.to_string_lossy().into_owned(),
    );
    // 服务进程的可执行文件就是 Electron：不进 Node 模式会以 Chromium 启动，
    // 派生 zygote/gpu/renderer 子进程而根本不执行 dsh（前端只看到端口没人监听）。
    envs.insert("ELECTRON_RUN_AS_NODE".to_string(), "1".to_string());

    configure_launch_environment(
        input.plugin,
        &input.node_abs,
        input.bin_dir,
        input.git_dir,
        input.user_pnpm,
        &input.active_profile,
        &input.profile_root,
        PnpmPaths { root: input.pnpm_root, binary: input.pnpm_binary },
        input.core_version,
        &input.setting.proxy_url,
        &input.notifications,
        envs,
    )
    .await?;
    Ok(())
}


pub(super) struct PreSpawnInput<'a> {
    pub(super) active_profile: &'a str,
    pub(super) base: &'a Path,
    pub(super) profile_root: &'a Path,
    pub(super) dsh_home: &'a Path,
    pub(super) dsh_binary_path: &'a Path,
    pub(super) caches: &'a RuntimeCaches,
    pub(super) plugin: &'a PluginServices,
    pub(super) workflow: &'a WorkflowServices,
    pub(super) node_abs: &'a Path,
    pub(super) setting: &'a config::Setting,
    pub(super) resources: &'a Option<PathBuf>,
    pub(super) pid_path: &'a Path,
}

pub(super) async fn prepare_pre_spawn(
    input: PreSpawnInput<'_>,
    envs: &mut HashMap<String, String>,
) -> Result<(PathBuf, Option<PathBuf>, u16, Option<u32>), String> {
    // 日志文件（前端日志面板读取）。
    // 每次真实启动前轮转：只保留最近 3 次启动的日志，旧文件后退为
    // `dsh-web.log.1` / `dsh-web.log.2`，避免单文件随多次启动无限增长。
    let log_path = config::service_log_path_from(&input.base, Some(&input.active_profile));
    fs::create_dir_all(log_path.parent().unwrap_or_else(|| std::path::Path::new(".")))
        .map_err(|e| format!("LOG_DIR_MKDIR_FAILED: create log dir failed: {e}"))?;
    rotate_prelaunch_service_logs(&log_path);

    reconcile_and_preflight_plugins(&input.profile_root, &input.dsh_home, &input.dsh_binary_path, input.caches,
        input.plugin).await?;

    let heap_mb =
        configure_harness_heap(input.workflow, &input.node_abs, input.setting.harness_max_heap_mb, envs).await;

    // dsh 的 Loader 在插件 dispose 时会把组合后的整棵 entry 树回写进
    // `cordis.yml`（dsh-app-boot：plugin self-disposing persists the current
    // tree）。上一轮被杀/崩溃的 dsh 若在「新进程 prepareProfile 重置之后、
    // Include 读取之前」完成回写，新 boot 会读到已含 bundle 组合行的文件，
    // 再叠加同一批 patch → duplicate loader entry（本会话实测特征
    // `duplicate loader entry id: dsh-tauri-worktree`）。spawn 前最后一刻重置
    // profile 根关闭常见窗口；回写恰好落在探测窗口内的残余竞态由下方
    // Windows 分支的「早期退出重试」兜底。
    reset_active_profile_root(&input.profile_root);

    // 本地插件热重载：把已挂载的本地路径插件源码目录折算成桌面端独占的补丁层，
    // 随启动以 `--patch` 注入核心 HMR（本地插件没有版本号可升级，改源码即时生效）。
    // 该层只在本次进程有效，每次启动都要按当前安装状态重算；没有本地插件时不传
    // `--patch`（指向不存在的文件会让核心在读取补丁层时直接失败）。
    let hmr_patch = crate::service::plugin::local_plugin_hmr_sync_at(
        &input.base,
        &input.profile_root,
        input.resources.as_deref(),
        input.setting.local_plugin_hmr,
    );
    if let Some(path) = hmr_patch.as_deref() {
        log::info!("Injecting local input.plugin HMR layer: {}", path.display());
    }

    if let Some(parent) = input.pid_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let port = input.setting.port;
    Ok((log_path, hmr_patch, port, heap_mb))
}
