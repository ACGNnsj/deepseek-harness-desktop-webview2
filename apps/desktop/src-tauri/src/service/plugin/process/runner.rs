use super::stream::{drain_captured, spawn_line_emitter, wait_emitters_done};
use super::{
    OPERATION_CANCELLED_PREFIX, PidGuard, ProcessOwner, acquire_process_lock,
    mark_process_cleanup_failed, new_process_owner, register_install_cancel,
    release_process_cleanup,
};
use crate::Window;
use crate::app_services::ensure_services;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::Manager;

#[cfg(windows)]
use crate::service::workflow;
#[cfg(not(windows))]
use std::process::{Command, Stdio};


/// 插件子进程里由桌面端统一接管的 pnpm 环境交接变量。
///
/// 这些变量决定 shim 或 pnpm 包装器最终执行哪份 pnpm：继承自父进程的旧值会把
/// 探测选中的 bundled pnpm 悄悄换回用户 pnpm（例如 nvm-windows 的代理）。
/// `build_plugin_envs` 只显式写入本次要用的键；其余键在 spawn 边界从继承环境里整条剔除。
pub(crate) const PNPM_CHILD_ENV_VARS: &[&str] = &[
    "DSH_PREFER_BUNDLED_PNPM",
    "DSH_PNPM_BIN",
    "DSH_PNPM",
    "DSH_PNPM_CLI",
    "DSH_TOOLCHAIN_PNPM_CLI",
    "DSH_TOOLCHAIN_PNPM_NATIVE",
];

pub(super) fn plugin_env_removals(envs: &HashMap<String, String>) -> Vec<&'static str> {
    PNPM_CHILD_ENV_VARS
        .iter()
        .copied()
        .filter(|key| !envs.contains_key(*key))
        .collect()
}


#[cfg(windows)]
struct WaitableHandle(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
unsafe impl Send for WaitableHandle {}

pub(super) fn cancelled_outcome(cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::Relaxed) {
        Err(format!(
            "{OPERATION_CANCELLED_PREFIX} plugin operation was cancelled"
        ))
    } else {
        Ok(())
    }
}

pub(super) fn desktop_profile_carrier_insert_at(args: &[OsString]) -> Option<usize> {
    let carrier = crate::service::profile::carrier_node_args(false);
    if carrier.iter().all(|needle| args.iter().any(|arg| arg == needle)) {
        return None;
    }

    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--require" {
            index += 2;
            continue;
        }
        if arg == crate::config::proxy::NODE_SYSTEM_CA_FLAG {
            index += 1;
            continue;
        }
        break;
    }

    if args.get(index + 1).is_some_and(|arg| arg == "plugin")
        && args.get(index + 2).is_some_and(|arg| arg == "--profile")
        && args
            .get(index + 3)
            .is_some_and(|arg| arg == crate::service::profile::DESKTOP_PROFILE)
    {
        Some(index)
    } else {
        None
    }
}

/// 启动 `dsh plugin` 进程并等待结束，返回 `(退出码, 捕获的完整输出)`。
///
/// 输出仍然逐行实时转发为 `preinstall-log` 事件（供前端进度反馈），同时把
/// 全部行追加进共享缓冲区并返回——安装失败时 pnpm 会在错误里印出
/// `allowBuilds:` 允许键（git depPath / 被忽略的构建包名），调用方需要这段
/// 文本去解析并重试。
pub(crate) async fn run_plugin_process(
    node: &Path,
    args: &[OsString],
    cwd: &Path,
    envs: &HashMap<String, String>,
    window: &Window,
    owner: ProcessOwner,
) -> Result<(i32, String), String> {
    // 调用方可能在脚本路径前插入 --use-system-ca，先跳过这些 Node 选项再识别
    // `plugin --profile desktop`；已带整段 carrier 时不再重复注入。
    let mut rewritten_args;
    let args = if let Some(insert_at) = desktop_profile_carrier_insert_at(args) {
        rewritten_args = Vec::with_capacity(args.len() + 2);
        rewritten_args.extend_from_slice(&args[..insert_at]);
        rewritten_args.extend(crate::service::profile::carrier_node_args(false));
        rewritten_args.extend_from_slice(&args[insert_at..]);
        rewritten_args.as_slice()
    } else {
        args
    };
    let process_guard = acquire_process_lock(&ensure_services(window.app_handle()).plugin).await?;
    let captured = Arc::new(Mutex::new(String::new()));
    let removals = plugin_env_removals(envs);

    #[cfg(windows)]
    {
        let (stdout, stderr, pid, handle) =
            workflow::win_spawn::spawn_with_hidden_console_owned(
                node,
                args,
                Some(cwd),
                envs,
                &removals,
            )
            .map_err(|e| format!("PREINSTALL_SPAWN: {e}"))?;
        let pid_guard = PidGuard::set(&ensure_services(window.app_handle()).plugin, owner, pid);
        let cancelled = pid_guard.cancelled.clone();
        log::info!("dsh plugin install started, pid {pid}");

        let (done_tx, mut done_rx) = tokio::sync::mpsc::channel::<()>(2);
        spawn_line_emitter(stdout, window.clone(), captured.clone(), done_tx.clone());
        spawn_line_emitter(stderr, window.clone(), captured.clone(), done_tx.clone());
        drop(done_tx);

        let handle = WaitableHandle(handle);
        let exit_code = tauri::async_runtime::spawn_blocking(move || {
            let _process_guard = process_guard;
            let _pid_guard = pid_guard;
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Threading::{
                GetExitCodeProcess, WaitForSingleObject, INFINITE,
            };
            let handle = handle;
            unsafe {
                let wait = WaitForSingleObject(handle.0, INFINITE);
                let mut code: u32 = 0;
                if GetExitCodeProcess(handle.0, &mut code) == 0 {
                    code = wait;
                }
                CloseHandle(handle.0);
                code as i32
            }
        })
        .await
        .map_err(|e| format!("PREINSTALL_WAIT: {e}"))?;

        wait_emitters_done(&mut done_rx, 2).await;
        cancelled_outcome(&cancelled)?;
        Ok((exit_code, drain_captured(captured)))
    }

    #[cfg(not(windows))]
    {
        use std::os::unix::process::CommandExt;
        let mut command = Command::new(node);
        command
            .args(args)
            .envs(envs)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // 独立进程组：取消时可用 `kill(-pid, ...)` 一次结束整棵安装进程树
            .process_group(0);
        for key in &removals {
            command.env_remove(key);
        }
        let mut child = command
            .spawn()
            .map_err(|e| format!("PREINSTALL_SPAWN: {e}"))?;

        let pid = child.id();
        let pid_guard = PidGuard::set(&ensure_services(window.app_handle()).plugin, owner, pid);
        let cancelled = pid_guard.cancelled.clone();
        // 绑定守卫实例：本 cfg 块作用域结束时自动把共享 PID 槽复位为 None，
        // 避免把「这一次安装」的 PID 泄漏给之后的取消/下一次安装（误杀无关进程）。
        // 若 spawn_blocking 因错误提前 `?` 返回，守卫同样会 Drop 复位。
        log::info!("dsh plugin install started, pid {pid}");

        let (done_tx, mut done_rx) = tokio::sync::mpsc::channel::<()>(2);
        let mut emitters = 0usize;
        if let Some(stdout) = child.stdout.take() {
            spawn_line_emitter(stdout, window.clone(), captured.clone(), done_tx.clone());
            emitters += 1;
        }
        if let Some(stderr) = child.stderr.take() {
            spawn_line_emitter(stderr, window.clone(), captured.clone(), done_tx.clone());
            emitters += 1;
        }
        drop(done_tx);

        let exit_code = tauri::async_runtime::spawn_blocking(move || {
            let _process_guard = process_guard;
            let _pid_guard = pid_guard;
            child.wait().map(|s| s.code().unwrap_or(1)).unwrap_or(1)
        })
        .await
        .map_err(|e| format!("PREINSTALL_WAIT: {e}"))?;

        wait_emitters_done(&mut done_rx, emitters).await;
        cancelled_outcome(&cancelled)?;
        Ok((exit_code, drain_captured(captured)))
    }
}

