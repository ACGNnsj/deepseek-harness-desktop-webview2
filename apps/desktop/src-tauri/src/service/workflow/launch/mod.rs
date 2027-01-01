//! Harness 服务启动编排：`start` / `restart` / `launch`，含端口自愈
//! （避让递增 + 回落、等待释放）、补丁挂点与 Windows 隐藏控制台启动。

use crate::app_services::{PluginServices, RuntimeCaches, WorkflowServices, ensure_services};
use crate::config;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use tauri::Manager;

#[cfg(unix)]
use super::process::{signal_exit_code, warn_if_inotify_watch_limit_low};
use super::process::{
    LaunchGuard, OwnedProcess, has_owned_process, launch_guard,
    on_owned_process_exit_at, register_owned_process, stop, take_startup_sweep,
    terminate_stale_harness_processes,
};
use super::instances::ProfileCtx;
use super::status;
#[cfg(windows)]
use super::sweep::{dsh_bin_open_error, relaunch_marker_path, relaunch_via_shell_escape};
use super::utils::{append_log, rotate_service_log, spawn_output_readers, wait_for_port_release};
use super::win_inspector;

mod prepare;
mod supervise;
#[cfg(test)]
mod tests;

pub use prepare::*;
pub use supervise::*;

const PORT_RELEASE_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);


fn skip_existing_launch(ctx: &ProfileCtx, app_handle: &crate::AppHandle) -> bool {
    if has_owned_process(ctx) {
        log::info!("Owned Harness process is already running, skipping launch");
        return true;
    }
    if super::daemon::adopt_existing(ctx, app_handle, Some(ctx.profile())) {
        log::info!("Adopted detached Harness process, skipping launch");
        return true;
    }
    false
}

fn rotate_prelaunch_service_logs(log_path: &PathBuf) {
    rotate_service_log(log_path, 3);
    #[cfg(unix)]
    if super::daemon::isolated_harness_enabled() {
        rotate_service_log(&super::utils::detached_stderr_log_path(log_path), 3);
    }
}

fn remove_marker_after_release(pid_path: &Path, pid: u32, released: bool) {
    if released {
        super::daemon::remove_marker_for_pid(pid_path, pid);
    }
}

/// 检测并启动 Harness 服务
pub async fn start(
    ctx: &ProfileCtx,
    app_handle: crate::AppHandle,
) -> Result<(), String> {
    start_with_optional_transition(ctx, app_handle, None).await
}

pub(crate) async fn start_with_transition(
    ctx: &ProfileCtx,
    app_handle: crate::AppHandle,
    transition: tokio::sync::OwnedMutexGuard<()>,
) -> Result<(), String> {
    start_with_optional_transition(ctx, app_handle, Some(transition)).await
}

async fn start_with_optional_transition(
    ctx: &ProfileCtx,
    app_handle: crate::AppHandle,
    transition: Option<tokio::sync::OwnedMutexGuard<()>>,
) -> Result<(), String> {
    // 先于 `installed` 判断：未安装时安装流程也在当前进程里跑 pnpm，继承的强制
    // 策略同样会让新建的 junction 读不回来，必须在任何安装动作前脱离。
    #[cfg(windows)]
    escape_inherited_redirection_guard(&app_handle)?;

    let setting = config::get_store_dat_setting(&app_handle);
    // 活动核心的入口：本地核心存在时优先本地（需求 3），否则预打包
    super::instances::clear_process_exit(ctx);
    let dsh_binary_path = crate::service::core::active_dsh_binary(&app_handle);

    if !setting.installed {
        log::debug!("Harness not installed, skipping startup");
        return Ok(());
    }
    if !config::core_entry_exists(&ensure_services(&app_handle).caches.catalogs, &dsh_binary_path) {
        // Windows RedirectionGuard(448)：安装器继承的强制执行上下文永不自行恢复，
        // 先尝试通过 explorer 逃逸重拉（见 relaunch_via_shell_escape 注释），
        // 成功则本进程退出；未命中（重拉未逃逸/非 448）才走常规缺失处理。
        #[cfg(windows)]
        if dsh_bin_open_error(&app_handle) == Some(448) {
            // 重拉本身失败（标记/可执行文件不可用或并发交接未完成）不是「核心缺失」，
            // 必须把可分类错误抛给启动编排，绝不能继续把 installed 复位。
            relaunch_via_shell_escape(&app_handle)?;
        }
        config::update_store_dat_setting(&app_handle, |setting| setting.installed = false);
        // 状态变更需要 info 级落盘：这是「store 显示未安装」的源头之一
        // （核心文件短暂缺失被复位），自更新后自动重开走进安装分支多由此触发。
        log::info!("Runtime files missing (node/dsh), resetting installed flag");
        return Ok(());
    }

    if has_owned_process(ctx) {
        log::info!("Owned Harness process is already running");
        status::set_status(ctx, status::Status::Running);
        status::emit_status(ctx, &app_handle);
        return Ok(());
    }

    log::info!("Starting Harness service");
    status::set_status(ctx, status::Status::Starting);
    status::emit_status(ctx, &app_handle);
    if let Err(e) = launch_with_optional_transition(ctx, app_handle.clone(), transition).await {
        if crate::service::core::active_source(&app_handle) == crate::service::core::CoreSource::Local {
            log::error!(
                "Harness startup failed with local core active; \
                 attempting fallback to app-bundled core: {e}"
            );
            crate::service::core::set_active(ctx, &app_handle, "app-bundled")
                .await
                .ok();
            crate::service::workflow::status::set_status(ctx, crate::service::workflow::status::Status::Stopped);
            crate::service::workflow::status::emit_status(ctx, &app_handle);
        }
        return Err(e);
    }
    // 之后由 scheduler/task/tick_check_dsh_process/mod.rs 检测状态

    Ok(())
}

/// 重启 Harness 服务
pub async fn restart(
    ctx: &ProfileCtx,
    app_handle: crate::AppHandle,
) -> Result<(), String> {
    log::info!("Restarting Harness service");

    // 1. 停止现有服务
    stop(ctx, app_handle.clone()).await?;

    // 2. 重新启动
    start(ctx, app_handle).await?;

    Ok(())
}

/// 把 active profile 的 `cordis.yml` 重置为官方空根。
///
/// dsh 的 Loader 在插件 dispose 时会把组合后的整棵 entry 树回写进
/// `cordis.yml`（dsh-app-boot：plugin self-disposing persists the current
/// tree）。上一轮被杀/崩溃的 dsh 若留下组合行，新 boot 会读到已含 bundle 行的
/// 文件，再叠加同一批 patch → `duplicate loader entry`。spawn 前与「早期退出
/// 重试」各调用一次，把竞态窗口关闭到最小；文件已是空根时静默跳过。
fn reset_active_profile_root(profile_root: &Path) {
    if !profile_root.is_dir() {
        return;
    }
    let root_config = profile_root.join("cordis.yml");
    const PROFILE_ROOT_EMPTY: &str = "# dsh profile root — an empty entry list. The tree is composed as patches:\n# each bundle in package.json's dsh.profile.bundles, then cordis.patch.yml, then any\n# --patch overlays. Edit cordis.patch.yml, not this file.\n[]\n";
    if std::fs::read_to_string(&root_config).ok().as_deref() != Some(PROFILE_ROOT_EMPTY) {
        if let Err(e) = std::fs::write(&root_config, PROFILE_ROOT_EMPTY) {
            log::warn!("PROFILE_ROOT_RESET_FAILED: {}: {e}", root_config.display());
        } else {
            log::info!(
                "Reset stale profile root before spawn: {}",
                root_config.display()
            );
        }
    }
}

/// 启动 Harness 服务进程
pub async fn launch(ctx: &ProfileCtx, app_handle: crate::AppHandle) -> Result<(), String> {
    launch_with_optional_transition(ctx, app_handle, None).await
}

async fn launch_with_optional_transition(
    ctx: &ProfileCtx,
    app_handle: crate::AppHandle,
    transition: Option<tokio::sync::OwnedMutexGuard<()>>,
) -> Result<(), String> {
    // start 是常规启动入口，auto_start 关闭时前端还会走 launch_harness 直接调
    // launch；两处都必须先做逃逸探测（448 下插件核对必失败，见
    // [`escape_inherited_redirection_guard`]）。
    #[cfg(windows)]
    escape_inherited_redirection_guard(&app_handle)?;

    // 启动分段计时（issue #766）：只写日志，不改控制流。每段一行 `STARTUP_PHASE`，
    // `ms` 是本段耗时、`total` 是本次 launch 的累计耗时。启动慢的归因过去只能靠
    // 时间戳猜测（同一进程内 auto_start 与前端 invoke 并发交错），埋点后可直接
    // 从 desktop.log 读出「哪一段慢、慢多少」。
    let startup_started = std::time::Instant::now();
    let mut phase_started = startup_started;
    // 段末打点：`ms` 为上一段耗时，`total` 为 launch 累计。closure 只服务本函数，
    // 因此就地定义而不抽成独立模块/工具。
    let mark_phase = |name: &str, phase_started: &mut std::time::Instant| {
        let now = std::time::Instant::now();
        log::info!(
            "STARTUP_PHASE: name={name} ms={} total={}",
            now.duration_since(*phase_started).as_millis(),
            now.duration_since(startup_started).as_millis()
        );
        *phase_started = now;
    };
    let mut setting = config::get_store_dat_setting(&app_handle);
    setting.port = ctx.port(&app_handle);
    let services = ensure_services(&app_handle);
    let _transition_guard = match transition {
        Some(guard) => guard,
        None => {
            let transition = super::process::acquire_core_transition_for_install(&services.workflow);
            tokio::pin!(transition);
            loop {
                if launch_guard(ctx).load(Ordering::SeqCst) && has_owned_process(ctx) {
                    return Ok(());
                }
                tokio::select! {
                    guard = &mut transition => break guard?,
                    _ = tokio::time::sleep(std::time::Duration::from_millis(20)) => {}
                }
            }
        }
    };
    let dsh_binary_path = crate::service::core::active_dsh_binary(&app_handle);

    log::debug!("Checking Harness path: {:?}", dsh_binary_path);
    // 托管核心是 asar 归档，入口在归档内部：std::fs 看不到它，只能按归档判定。
    if !config::core_entry_exists(&ensure_services(&app_handle).caches.catalogs, &dsh_binary_path) {
        log::error!("Harness not installed");
        return Err("HARNESS_NOT_FOUND: Harness not installed".to_string());
    }
    if dsh_binary_path == config::get_dsh_binary_path(&app_handle) {
        let core_dir = config::get_dsh_install_path(&app_handle);
        let tag = (config::dependencies::bundled_core_dir(&app_handle).as_ref() != Some(&core_dir))
            .then(|| crate::service::core::recorded_core_identity(&app_handle))
            .flatten();
        let baseline = config::manifest::minimum_dsh_version(&app_handle);
        crate::service::core::ensure_app_core_supported(&ensure_services(&app_handle).caches,
            &core_dir,
            tag.as_deref(),
            baseline.as_deref(),
        )?;
    }
    mark_phase("resolve", &mut phase_started);

    // 从这里开始持有与核心切换共用的互斥锁：最终状态检查、启动守卫、残留清扫
    // 及新进程登记必须处于同一临界区，避免切换在检查后插入。

    // 避免重复启动（配合启动守卫，确保并发调用只拉起一个进程）
    if skip_existing_launch(ctx, &app_handle) {
        return Ok(());
    }
    if launch_guard(ctx)
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        log::info!("Harness launch already in progress, skipping");
        return Ok(());
    }
    let _launch_guard = LaunchGuard(launch_guard(ctx));
    // 只有持有启动守卫的这条路径清扫残留：并发启动的其它调用已在守卫处返回，
    // 不会误杀刚拉起的进程。崩溃/强杀残留的孤儿 Harness 实例（不在
    // .harness.pid 标记中）持续占用配置端口与 dependencies/dsh 的文件句柄，
    // 不清扫会导致端口一路漂移（3080→…→3085，issue #91）并让后续目录互换
    // 失败（os error 32）。按命令行路径精确匹配本应用 dsh 服务，不会误杀
    // 用户其它 node 程序。
    //
    // setup 阶段（workflow::sweep_orphan_harness）已在本次启动里清扫过一次，
    // 期间本应用没有拉起任何进程，重复枚举同一份快照没有新结论（Windows 上
    // 一次全量枚举约 0.3–0.6s），因此只在尚未清扫时才执行。
    {
        let handle = app_handle.clone();
        tauri::async_runtime::spawn_blocking(move || {
            if take_startup_sweep(&handle) {
                let result = terminate_stale_harness_processes(&handle);
                if result.is_err() {
                    super::process::retry_startup_sweep(&handle);
                }
                result
            } else {
                log::debug!(
                    "Skipping pre-launch stale Harness sweep: already swept during this launch"
                );
                Ok(())
            }
        })
        .await
        .map_err(|error| format!("HARNESS_SWEEP_FAILED: {error}"))??;
    }

    // 构造环境变量：隔离的 $DSH_HOME + 隐私默认（关闭遥测）
    //
    // 建目录 + 可写性预检（issue #466）：`~/.dsh` 属主不是当前用户时（典型：此前
    // 用 sudo 运行过 dsh，macOS 的 sudo 保留 $HOME），读得到、写不了——dsh 起来后
    // 必然崩在写 cordis.yml/settings.yaml 上，前端只能看到
    // 「Harness exited early: exit status: 1」，完全不可行动。这里提前阻断并给出
    // 可直接粘贴的 chown 指引。
    let dsh_home = config::get_dsh_data_path(&app_handle);
    crate::service::perm::ensure_dir_writable(&dsh_home, "DSH_HOME_MKDIR_FAILED")?;
    // 当前档案目录同样必须在 spawn 前可写：`$DSH_HOME` 可写不代表档案可写——属主
    // 错位可能只落在 `profiles` 或 `profiles/<id>` 上（新建档案要写 `profiles`，
    // 因此父目录不可写同样是致命状态）。
    //
    // 先确保默认档案目录存在（幂等）：desktop::setup 的引导若失败（磁盘/权限抖动）
    // 或本进程没进过 setup，这里兜底。最佳努力：失败只告警，不阻断启动。
    crate::service::profile::ensure_desktop_profile(&app_handle);

    // 预检不创建目录，避免抢先建出半初始化档案（issue #452）。
    crate::service::perm::ensure_writable_path(
        &crate::service::profile::profile_dir_of(&app_handle, ctx.profile()),
        &dsh_home,
        "PROFILE_NOT_WRITABLE",
    )?;

    // 核心 bundle 层自愈（issue #452）：当前档案的 `dsh.profile.bundles` 必须带
    // 桌面端内嵌 web UI 依赖的 `@deepseek-ai/dsh-base` + `@deepseek-ai/dsh-web-app`
    // （顺序即补丁层应用顺序）。档案目录被 CLI/外部初始化过（`dsh plugin add`
    // 对无清单目录只写 dsh-base）、首次初始化中途失败、用户手工编辑清单都会剥掉
    // web 层，此时宿主不提供 webServer/connection/webRuntime，内置插件与市场插件
    // 全部停在 pending，服务启动必然失败——日志只显示「N entries did not
    // activate / waiting for service: webServer」，看不出根因。缺失时按官方 web
    // 模板补齐（只补不删，用户插件条目原样保留），本轮启动即可恢复。必须在
    // 任何插件操作与 spawn 之前做。最佳努力：失败只告警，不阻断启动。
    if let Err(e) = crate::service::profile::ensure_active_profile_core_bundles(
        &app_handle,
        ctx.profile(),
    ) {
        log::warn!("ensure active profile core bundles failed: {e}");
    }
    mark_phase("profile_prepare", &mut phase_started);

    // 启动阶段并行化：端口自愈/占用检查只碰 TCP 与 `ctx.set_port`，与档案侧的
    // 插件自检链、核心运行时准备无文件写入交集，可与后者用 `join!` 并发。
    // 插件自检链与 `prepare_active_runtime` 都会改写 `package.json` 和
    // `node_modules/@deepseek-ai/*`（后者按快照清理未声明核心包），并发会产生
    // 陈旧快照误删与 Windows 文件句柄冲突，因此这两步仍保持「插件链 → 核心准备」
    // 的严格顺序。
    let port_branch = async {
        // 端口自愈：自动避让递增（配置端口被占 → 逐级顶高）遗留的非默认端口，
        // 在回落目标（用户手动端口 manual_port，否则默认端口）空闲时回落，避免
        // 端口只增不减、一路从 3080 漂到 3084+（issue #91）。先于
        // wait_for_port_release 探测：既然放弃旧端口，就无需等它释放。
        let heal_target = setting.manual_port.unwrap_or(config::default_port());
        let requested_port = heal_target;
        let entry = dsh_binary_path.clone();
        let heal_ctx = ctx.clone();
        let heal_target_free = tauri::async_runtime::spawn_blocking(move || {
            wait_for_port_release(heal_target, PORT_RELEASE_WAIT);
            prepare_port(&heal_ctx, &entry, heal_target)
        })
        .await
        .map_err(|error| format!("HARNESS_CLEANUP_FAILED: {error}"))??;
        let healed_port = resolve_heal_port(setting.port, heal_target, heal_target_free);
        if healed_port != setting.port {
            log::info!(
                "Harness port healed from {} back to {} (no longer occupied)",
                setting.port,
                healed_port
            );
            setting.port = healed_port;
            ctx.set_port(setting.port);
        }

        // 端口冲突时从当前值开始逐个递增，并持久化最终选择供所有调用方复用。
        // 注意：上个会话的残留 dsh 进程刚被我们结束/清扫（sweep_orphan、stop、
        // stop_on_exit），TCP 端口释放存在短暂滞后——此刻立刻探测会把“刚释放的
        // 端口”误判为仍占用，从而把配置端口永久顶高（dev 热更新下 3081→3082→…
        // 一路漂移，表现为“端口持续累加 + 首次启动超时、刷新后恢复”）。先留出
        // 窗口等配置端口回落为空闲，再决定是否真的逐级递增。
        // 有界轮询是阻塞等待，交给阻塞线程池，避免占用启动所在的 Tokio 执行线程。
        let port = setting.port;
        let entry = dsh_binary_path.clone();
        let port_ctx = ctx.clone();
        let available_port = tauri::async_runtime::spawn_blocking(move || {
            if port != heal_target {
                wait_for_port_release(port, PORT_RELEASE_WAIT);
            }
            find_available_port(&port_ctx, port, &entry)
        })
        .await
        .map_err(|error| format!("HARNESS_CLEANUP_FAILED: {error}"))??;
        if available_port != setting.port {
            log::info!(
                "Harness port changed from {} to {} because the configured port is occupied",
                setting.port,
                available_port
            );
            setting.port = available_port;
            ctx.set_port(setting.port);
        }
        ctx.set_port(setting.port);
        mark_phase("stale_sweep_and_port", &mut phase_started);
        Ok::<_, String>((setting, requested_port))
    };

    let plugins_and_core_branch = async {
        let mut branch_started = std::time::Instant::now();
        // Linux 起步前探测 inotify 监视上限：harness 服务（dsh web）用 chokidar 递归
        // 监视 profile 目录，上限过低会在启动一瞬间抛 ENOSPC 直接退出（issue #116）。
        // 进程无法自我调高该参数，这里只做告警（启动日志 + 读取 run logs 中的环境信息），
        // 前端据服务日志的 ENOSPC 特征给出「调高 fs.inotify.max_user_watches」的针对性提示。
        #[cfg(unix)]
        warn_if_inotify_watch_limit_low();

        // Windows：剥离历史遗留的 `dsh-win-terminal-inspector` 注入行（幂等，官方核心
        // 自 0.1.0-rc.8 起内置 inspector）。最佳努力：失败只告警，不阻断启动。
        if let Err(e) = win_inspector::apply(ctx, &app_handle) {
            log::warn!("win32 legacy patch cleanup failed: {e}");
        }
        // 启动时确保 profile 的 .npmrc 写入 confirmModulesPurge=false（幂等、保留
        // 已有配置）。最佳努力：失败只告警，不阻断启动。
        if let Err(e) = crate::service::plugin::ensure_profile_npmrc(ctx, &app_handle) {
            log::warn!("ensure profile .npmrc failed: {e}");
        }
        // 弃用插件退役：清单 plugins.depercated 登记的插件若还在档案里，启动前移除。
        // 它们与新核心不兼容，留着会被 loader 展开成启动白屏（Failed to load plugins），
        // 而界面已不列这些 id，用户没有别的卸载入口。最佳努力：失败只告警，不阻断启动。
        if let Err(e) = crate::service::plugin::retire_deprecated_plugins(ctx, &app_handle) {
            log::warn!("retire deprecated plugins failed: {e}");
        }
        mark_phase("retire_deprecated_plugins", &mut branch_started);
        if let Err(e) = crate::service::plugin::ensure_internal_plugins(ctx, &app_handle).await {
            if crate::service::plugin::is_internal_plugin_startup_failure(&e) {
                log::error!("ensure internal plugins blocked startup: {e}");
                return Err(e);
            }
            log::warn!("ensure internal plugins failed: {e}");
        }
        mark_phase("ensure_internal_plugins", &mut branch_started);
        // 预装插件完整性自检：清单引用的预装插件若在 node_modules 缺失产物，服务
        // 启动时 loader 会对每个缺失插件抛 ERR_MODULE_NOT_FOUND 而整体失败（issue
        // #90，日志特征 `Cannot find package`）。用 `pnpm install` 以现有 manifest +
        // lockfile 为准重建依赖图修复；普通修复失败只告警并给缺失插件记录错误标记
        // （启动失败场景由前端 recovery 对话框兜底，见 service::plugin::recovery），
        // 只有进程清理/协调器失败会作为 Err 传上来并终止启动。
        if let Err(e) = crate::service::plugin::ensure_preset_plugins(ctx, &app_handle).await {
            log::error!("ensure preset plugins blocked by unconfirmed process cleanup: {e}");
            return Err(e);
        }
        mark_phase("ensure_preset_plugins", &mut branch_started);
        if let Err(e) = crate::service::core::prepare_active_runtime(ctx, &app_handle).await {
            log::error!("prepare active core runtime failed: {e}");
            return Err(e);
        }
        mark_phase("prepare_active_runtime", &mut branch_started);
        Ok::<_, String>(())
    };

    // 任一分支失败也等待另一分支跑完再返回，避免 spawn_blocking 端口探测或
    // 已拉起的 pnpm 子进程在 launch 返回后继续改写端口/档案状态。
    let (port_result, plugins_and_core_result) =
        tokio::join!(port_branch, plugins_and_core_branch);
    let (updated_setting, requested_port) = port_result?;
    plugins_and_core_result?;
    setting = updated_setting;
    let plan = LaunchPlan {
        setting,
        profile_root: crate::service::profile::profile_dir_of(&app_handle, ctx.profile()),
        ctx: ctx.clone(),
        dsh_binary: dsh_binary_path,
        core_dir: crate::service::core::active_core_dir(&app_handle),
        local_core_dir: (crate::service::core::active_source(&app_handle)
            == crate::service::core::CoreSource::Local)
            .then(|| crate::service::core::active_core_dir(&app_handle)),
        dsh_home,
        base: config::get_base_dir(&app_handle),
        bin_dir: crate::service::cli::get_bin_dir(&app_handle),
        pnpm_root: config::get_pnpm_install_path(&app_handle),
        pnpm_binary: config::get_pnpm_binary_path(&app_handle),
        pid_path: super::sweep::harness_pid_path(&app_handle, Some(ctx.profile())),
        resources: app_handle.path().resource_dir().ok(),
        git_dir: config::get_git_cmd_dir(&app_handle),
        user_pnpm: crate::service::cli::find_user_pnpm(&app_handle),
        core_version: crate::service::core::active_version(&app_handle),
        requested_port,
    };
    let notifications = Arc::new(OnceLock::new());
    let services = ensure_services(&app_handle);
    let _ = notifications.set(app_handle.clone());
    launch_prepared(
        plan,
        (_launch_guard, _transition_guard),
        notifications,
        &services.caches,
        &services.workflow,
        &services.plugin,
        #[cfg(windows)]
        None,
    )
    .await
}
