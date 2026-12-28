use super::*;

/// 只结束本应用当前进程创建并仍持有的 Harness 进程树。
///
/// 返回是否真的结束了一个进程：调用方据此决定要不要等端口释放。没有持有进程时
/// 是纯 no-op，不该白等——退出与安装器路径都在用户可见的关键路径上。
pub fn terminate_owned_process(ctx: &ProfileCtx) -> Result<bool, ()> {
    // 一次性取出 PID+句柄（成对），杜绝「PID 已清空/句柄未清」的漏杀窗口
    let Some(owned) = take_owned_process(ctx) else {
        return Ok(false);
    };

    #[cfg(windows)]
    {
        let handle = owned.handle.as_raw_handle();
        if let Err(error) = terminate_windows_process(owned.pid, handle, kill_pid_tree) {
            log::error!("{error}");
            log::error!("Harness process {} is still running after stop", owned.pid);
            let instance = ctx.instance();
            let mut guard = instance
                .process
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if guard.is_none() {
                *guard = Some(owned);
            }
            return Err(());
        }
    }

    #[cfg(target_os = "linux")]
    if let Some(expected_start) = owned.start_time.as_deref() {
        use super::super::daemon::LinuxProcessIdentity;
        match super::super::daemon::linux_process_termination_identity(owned.pid, expected_start) {
            LinuxProcessIdentity::Mismatch => {
                log::warn!(
                    "Owned Harness process {} no longer matches its recorded start time; skipping termination",
                    owned.pid
                );
                return Ok(true);
            }
            LinuxProcessIdentity::Alive => kill_pid_tree(owned.pid),
            LinuxProcessIdentity::Zombie | LinuxProcessIdentity::Unknown => {
                // 组长已退出或身份暂不可读时，只清理原进程组，不回退到可能已复用或
                // 已失效的单个 PID；同组后代仍需被终止。
                log::warn!(
                    "Owned Harness process {} has no directly signalable identity; terminating its process group only",
                    owned.pid
                );
                kill_process_group(owned.pid);
            }
        }
        return Ok(true);
    }

    #[cfg(unix)]
    {
        kill_pid_tree(owned.pid);
    }

    Ok(true)
}

#[cfg(unix)]
const STOP_GRACE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(300);
#[cfg(unix)]
const STOP_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(15);

#[cfg(unix)]
fn unix_target_exited(target: libc::pid_t) -> bool {
    if target == 0 || target == -1 {
        return false;
    }
    let rc = unsafe { libc::kill(target, 0) };
    rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// 等待目标进程/进程组响应 `SIGTERM` 退出：按 15ms 短间隔早退轮询，
/// 最多等待 `timeout`；已退出返回 `true`（调用方无需再发 `SIGKILL`）。
#[cfg(unix)]
fn wait_for_unix_exit(target: libc::pid_t, timeout: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if unix_target_exited(target) {
            return true;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return false;
        }
        std::thread::sleep(STOP_POLL_INTERVAL.min(deadline - now));
    }
}

#[cfg(target_os = "linux")]
pub fn kill_process_group(pid: u32) {
    let group = format!("-{pid}");
    if !signal_process(&group, "-TERM") {
        return;
    }
    if let Ok(target) = group.parse::<libc::pid_t>()
        && wait_for_unix_exit(target, STOP_GRACE_TIMEOUT)
    {
        return;
    }
    signal_process(&group, "-KILL");
}

/// 结束进程树（Windows `taskkill /PID <pid> /T /F`；Unix 负 PID 进程组，与
/// 启动时 `process_group(0)` 对应）。调用方需先确认 PID 确实指向目标进程。
pub fn kill_pid_tree(pid: u32) {
    #[cfg(windows)]
    {
        let mut cmd = Command::new("taskkill");
        cmd.args(["/PID", &pid.to_string(), "/T", "/F"]);
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::null());
        match cmd.output() {
            Ok(output) if output.status.success() => {}
            Ok(output) => log::error!(
                "Failed to stop Harness process tree {pid}: taskkill exited with {}",
                output.status
            ),
            Err(e) => log::error!("Failed to stop Harness process tree {pid}: {e}"),
        }
    }

    #[cfg(unix)]
    {
        // Harness 根进程启动在独立进程组中，负 PID 只作用于该进程树；手动通过
        // CLI 拉起的外围 dsh 进程未必有独立进程组（组信号报错），此时回退直接
        // 杀 PID——PID 的归属已由调用方确认（路径匹配或 .harness.pid 双重确认），
        // 绝不会误杀未知进程。
        let group = format!("-{pid}");
        let pid_str = pid.to_string();
        let wait_target = if signal_process(&group, "-TERM") {
            group.parse::<libc::pid_t>().ok()
        } else if signal_process(&pid_str, "-TERM") {
            pid_str.parse::<libc::pid_t>().ok()
        } else {
            return;
        };
        if let Some(target) = wait_target
            && wait_for_unix_exit(target, STOP_GRACE_TIMEOUT)
        {
            return;
        }
        if !signal_process(&group, "-KILL") {
            signal_process(&pid_str, "-KILL");
        }
    }
}

/// 向目标（PID 或负 PID 进程组）发信号；优先走 `libc::kill` 避免重复 fork/exec
/// 外部 `kill` 子进程，目标不存在或权限不足时返回 false。
#[cfg(unix)]
pub fn signal_process(target: &str, signal: &str) -> bool {
    if let Ok(pid) = target.parse::<libc::pid_t>()
        && pid != 0
        && pid != -1
    {
        let sig = match signal {
            "-TERM" | "TERM" => Some(libc::SIGTERM),
            "-KILL" | "KILL" => Some(libc::SIGKILL),
            "-0" | "0" => Some(0),
            _ => None,
        };
        if let Some(sig) = sig {
            return unsafe { libc::kill(pid, sig) == 0 };
        }
    }
    Command::new(super::super::utils::resolve_system_tool("kill"))
        .args([signal, "--", target])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}


#[cfg(unix)]
pub fn warn_if_inotify_watch_limit_low() {
    let Some(limit) = crate::config::linux_inotify_max_user_watches() else {
        return;
    };
    if limit < crate::config::MIN_INOTIFY_MAX_USER_WATCHES {
        log::warn!(
            "Linux inotify.max_user_watches is {} (below recommended {}); dsh web may crash with ENOSPC (issue #116). To fix, run `sudo sysctl fs.inotify.max_user_watches={}` and write the same value to /etc/sysctl.conf to persist.",
            limit,
            crate::config::MIN_INOTIFY_MAX_USER_WATCHES,
            crate::config::MIN_INOTIFY_MAX_USER_WATCHES,
        );
    }
}

/// 停止 Harness 服务
pub async fn stop<R: tauri::Runtime>(
    ctx: &ProfileCtx,
    app_handle: crate::AppHandle<R>,
) -> Result<(), String> {
    log::info!("Stopping Harness service...");
    // 重置启动守卫，确保后续 launch 可以重新拉起；仅结束持有的根进程树。
    // 进程终止涉及 WaitForSingleObject（至多 5s）与 taskkill/kill 等同步阻塞
    // 调用，移出 Tokio 执行线程避免卡住其他并发任务（WARN-7/P2-#20）。
    launch_guard(ctx).store(false, Ordering::SeqCst);
    let terminate_ctx = ctx.clone();
    let pid_path = harness_pid_path(&app_handle, Some(ctx.profile()));
    let terminated = tauri::async_runtime::spawn_blocking(move || {
        let terminated = terminate_owned_process(&terminate_ctx)?;
        let _ = fs::remove_file(&pid_path);
        Ok(terminated)
    })
    .await
    .map_err(|e| format!("STOP_FAILED: {e}"))?
    .map_err(|()| "STOP_FAILED: Harness process did not stop".to_string())?;

    let port = ctx.port(&app_handle);
    #[cfg(windows)]
    let entry = crate::service::core::active_dsh_binary(&app_handle);
    let reclaim_ctx = ctx.clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        if terminated && wait_for_port_release(port, PORT_RELEASE_WAIT) {
            return Ok(());
        }
        #[cfg(windows)]
        reclaim_orphan_port(&reclaim_ctx, &entry, port)?;
        Ok(())
    })
    .await
    .map_err(|error| format!("STOP_FAILED: {error}"))??;

    status::set_status(ctx, status::Status::Stopped);
    status::emit_status(ctx, &app_handle);
    Ok(())
}

/// 交付安装包前的同步停服：结束持有的 Harness 进程树 → 等端口释放 → 清清扫标记。
///
/// 安装器（Windows 的 `CheckIfAppIsRunning` → taskkill、macOS 安装脚本的
/// `CheckIfAppIsRunning`）会强杀桌面端进程，让应用走不到正常退出路径；桌面端一旦
/// 先消失，它持有的 Harness 子进程就变成孤儿继续占着配置端口，更新后新实例启动
/// 撞上 EADDRINUSE（表现为「更新后进不去」）。因此**打开安装包之前**必须先停服，
/// 这是平台无关的要求，不能只在某一条调用路径上做。
///
/// 同步、可在退出路径调用（无 async 运行时依赖）：进程从 SIGKILL 返回那一刻已死，
/// 但内核回收监听套接字仍有短暂滞后，故结束过进程后补一次有界等待，让紧随其后的
/// 安装器/新实例看到端口已释放。没持有进程时不等待，避免在用户可见路径上白耗。
pub fn stop_instance_for_installer(
    ctx: &ProfileCtx,
    app_handle: &crate::AppHandle,
) -> Result<(), String> {
    stop_instance_at(
        ctx,
        &harness_pid_path(app_handle, Some(ctx.profile())),
        ctx.port(app_handle),
        #[cfg(windows)]
        &crate::service::core::active_dsh_binary(app_handle),
    )
}

pub fn stop_instance_at(
    ctx: &ProfileCtx,
    pid_path: &Path,
    port: u16,
    #[cfg(windows)] entry: &Path,
) -> Result<(), String> {
    let terminated = terminate_owned_process(ctx)
        .map_err(|()| "STOP_FAILED: Harness process did not stop".to_string())?;
    #[cfg(not(windows))]
    if !terminated {
        return Ok(());
    }
    #[cfg(windows)]
    let _ = terminated;
    let _ = fs::remove_file(pid_path);
    if !wait_for_port_release(port, PORT_RELEASE_WAIT) {
        #[cfg(windows)]
        {
            reclaim_orphan_port(ctx, entry, port)?;
        }
    }
    log::info!("Harness stopped for installer handoff");
    Ok(())
}

/// 应用退出时同步回收 Harness 进程。
///
/// 退出路径上不更新状态，只结束当前应用持有的 Harness 进程树（与安装器交接共用
/// [`stop_for_installer`]，保证两条路径行为一致）。
pub fn stop_for_installer(app_handle: &crate::AppHandle) -> Result<(), String> {
    let mut contexts = super::super::instances::all_contexts();
    if contexts.is_empty() {
        contexts.push(super::super::instances::ProfileCtx::for_profile(
            crate::service::profile::active_profile(app_handle),
        ));
    }
    let mut result = Ok(());
    for ctx in &contexts {
        if let Err(error) = stop_instance_for_installer(ctx, app_handle) {
            result = Err(error);
        }
    }
    result
}

pub fn stop_on_exit(app_handle: &crate::AppHandle) {
    super::super::instances::begin_shutdown();
    if let Err(error) = stop_for_installer(app_handle) {
        log::error!("Harness exit cleanup failed: {error}");
    }
}
