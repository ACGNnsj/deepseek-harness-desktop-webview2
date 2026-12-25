//! 取消正在进行的预装插件安装。
//!
//! 跨平台结束由本应用拉起的 `dsh plugin` 安装进程树：
//! - Unix（macOS/Linux）：进程以独立进程组启动（`process_group(0)`，见
//!   `process.rs`），此处对注册的 PID 强制结束整组（含 pnpm / git 等子进程）；
//! - Windows：对创建时记录的精确 PID 执行 `taskkill /T /F`，不再按命令行模糊
//!   枚举，避免误杀其它插件操作或用户进程。
use tauri_specta::Event as _;

#[cfg(test)]
use crate::app_services::AppServices;
use crate::app_services::{PluginServices, ensure_services};
use crate::{AppHandle};
use serde::Serialize;
use std::sync::atomic::Ordering;
use tauri::{ Emitter, Manager};

use super::process::{ActivePluginProcess, ProcessOwner};

/// 前端监听“安装已取消”事件名
const PREINSTALL_CANCEL_EVENT: &str = "preinstall-cancelled";

/// 取消事件载荷（预留扩展字段）
#[derive(Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PreinstallCancelPayload {}

/// 强制结束当前插件安装进程树。返回是否找到并成功结束了活动进程。
pub(crate) async fn terminate_active_install(services: &PluginServices) -> bool {
    let signalled = super::process::cancel_waiting_installs(services);
    let active = super::process::active_plugin_processes(services);
    if active.is_empty() {
        if signalled {
            log::debug!("plugin install cancel: signalled install operation waiting before spawn");
        } else {
            log::debug!("plugin install cancel: no active install process");
        }
        return signalled;
    }
    let cancel_services = services.clone();
    tauri::async_runtime::spawn_blocking(move || terminate_pid_trees(&cancel_services, active))
        .await
        .unwrap_or_else(|e| {
            log::warn!("plugin install cancel task failed: {e}");
            false
        })
}

/// 退出前同步回收所有进行中的插件安装进程树（`RunEvent::Exit` 调用）。
///
/// 安装子进程以独立进程组启动（`process_group(0)`），父进程退出**不会**连带结束
/// 它们；而取消只由前端命令（`cancel_plugin_processes` / `cancel_internal_plugins`）
/// 触发。用户在安装看起来毫无进展时关窗，留下的孤儿会继续占着档案与 pnpm store，
/// 下一次启动的安装便排在它后面——表现为永久卡在「Loading internal plugins…」且
/// 后端日志一行输出都没有。回收必须在退出路径上显式做。
pub(crate) fn terminate_active_installs_blocking(services: &PluginServices) -> bool {
    let active = super::process::active_plugin_processes(services);
    if active.is_empty() {
        return false;
    }
    log::warn!(
        "plugin install cancel: reaping {} in-flight install process(es) before exit",
        active.len()
    );
    terminate_pid_trees(services, active)
}

/// 逐个结束进程树；单个失败不影响其余，返回是否全部成功。
fn terminate_pid_trees(services: &PluginServices, active: Vec<(ProcessOwner,
    ActivePluginProcess)>) -> bool {
    let mut all_terminated = true;
    for (owner, process) in active {
        let terminate = if process.child.is_some() {
            terminate_probe_tree
        } else {
            terminate_pid_tree
        };
        all_terminated &= terminate_registered_process(services, owner, &process, terminate);
    }
    all_terminated
}

pub(crate) fn terminate_registered_process(
    services: &PluginServices,
    owner: ProcessOwner,
    process: &ActivePluginProcess,
    terminate: impl FnOnce(u32) -> bool,
) -> bool {
    let Some(child) = &process.child else {
        process.cancelled.store(true, Ordering::Relaxed);
        return terminate(process.pid);
    };
    let mut child = child.lock().unwrap_or_else(|error| error.into_inner());
    let terminated = match child.try_wait() {
        Ok(Some(_)) => return true,
        Ok(None) => {
            process.cancelled.store(true, Ordering::Relaxed);
            let tree_killed = terminate(process.pid);
            let _ = child.kill();
            tree_killed
        }
        Err(error) => {
            log::warn!(
                "registered plugin process wait failed for pid {}: {error}",
                process.pid
            );
            false
        }
    };
    if !terminated {
        super::process::mark_process_cleanup_failed(
            services,
            owner,
            "PNPM_PROBE_TREE_CLEANUP_FAILED: pnpm version probe process tree termination was not confirmed".to_string(),
        );
    }
    terminated
}

pub(crate) async fn terminate_owned_install(services: &PluginServices,
    owner: ProcessOwner) -> bool {
    let Some(process) = super::process::active_plugin_process(services, owner) else {
        return false;
    };
    let cancel_services = services.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let terminate = if process.child.is_some() {
            terminate_probe_tree
        } else {
            terminate_pid_tree
        };
        terminate_registered_process(&cancel_services, owner, &process, terminate)
    })
    .await
    .unwrap_or_else(|e| {
        log::warn!("owned plugin install cancel task failed: {e}");
        false
    })
}

#[cfg(windows)]
const TASKKILL_TARGET_MISSING: i32 = 128;

#[cfg(windows)]
pub(crate) fn terminate_pid_tree(pid: u32) -> bool {
    use std::os::windows::process::CommandExt;
    let mut command = std::process::Command::new("taskkill");
    command
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .creation_flags(0x08000000);
    let code = command.status().ok().and_then(|status| status.code());
    let ok = taskkill_confirms_cleanup(code, || super::process::plugin_process_has_exited(pid));
    if ok && code != Some(0) {
        log::info!(
            "plugin install cancel: taskkill pid {pid} found no such process, process tree already gone"
        );
    } else {
        log::warn!("plugin install cancel: taskkill pid {pid} success={ok}");
    }
    ok
}

#[cfg(windows)]
fn taskkill_confirms_cleanup(code: Option<i32>, target_exited: impl FnOnce() -> bool) -> bool {
    match code {
        Some(0) => true,
        Some(TASKKILL_TARGET_MISSING) => target_exited(),
        _ => false,
    }
}

#[cfg(not(windows))]
pub(crate) fn terminate_pid_tree(pid: u32) -> bool {
    // `--` 防止负 PID 被解析为信号；KILL 保证忽略 TERM 的 pnpm/git 后代也退出。
    let group = std::process::Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    let direct = group
        || std::process::Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
    log::warn!("plugin install cancel: kill process group {pid} success={direct}");
    direct
}

#[cfg(windows)]
pub(crate) use terminate_pid_tree as terminate_probe_tree;

#[cfg(not(windows))]
pub(crate) fn terminate_probe_tree(pid: u32) -> bool {
    unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) == 0 }
}

/// 取消正在进行的预装插件安装。
pub async fn cancel(app_handle: &AppHandle) {
    terminate_active_install(&ensure_services(app_handle).plugin).await;

    if let Some(window) = app_handle.get_window("main") {
        let _ = crate::bridge::events::emit(&window.clone(), crate::bridge::events::PreinstallCancelled(PreinstallCancelPayload {}));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    fn spawn_hung_child() -> std::process::Child {
        use std::os::windows::process::CommandExt;
        let mut command = std::process::Command::new("cmd.exe");
        command
            .args(["/C", "ping -n 60 127.0.0.1 >NUL"])
            .creation_flags(0x08000000);
        command.spawn().unwrap()
    }

    #[cfg(unix)]
    fn spawn_hung_child() -> std::process::Child {
        use std::os::unix::process::CommandExt;
        let mut command = std::process::Command::new("sh");
        command.args(["-c", "sleep 60"]).process_group(0);
        command.spawn().unwrap()
    }

    #[tokio::test]
    async fn stale_probe_snapshot_never_kills_after_the_child_is_reaped() {
        let app_services = AppServices::default();
        use std::sync::{Arc, Mutex};

        let _test_guard = super::super::process::TEST_PROCESS_LOCK.lock().await;
        #[cfg(windows)]
        let child = {
            use std::os::windows::process::CommandExt;
            std::process::Command::new("cmd.exe")
                .creation_flags(0x08000000)
                .args(["/D", "/C", "exit 0"])
                .spawn()
                .unwrap()
        };
        #[cfg(unix)]
        let child = std::process::Command::new("sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let child = Arc::new(Mutex::new(child));
        let owner = super::super::process::new_process_owner();
        let guard = super::super::process::PidGuard::set_child(&app_services.plugin, owner, &child);
        let snapshot = super::super::process::active_plugin_processes(&app_services.plugin)
            .into_iter()
            .find(|(active_owner, _)| *active_owner == owner)
            .unwrap()
            .1;
        assert!(child.lock().unwrap().wait().unwrap().success());
        drop(guard);
        let mut killed = false;
        assert!(terminate_registered_process(&app_services.plugin, owner, &snapshot, |_| {
            killed = true;
            true
        }));
        assert!(
            !killed,
            "a copied probe record must preserve the reaped child identity"
        );
        assert_eq!(super::super::process::active_plugin_pid(&app_services.plugin, owner), None);
    }

    #[tokio::test]
    async fn failed_probe_cancel_keeps_tree_failure_after_root_exit() {
        let app_services = AppServices::default();
        use std::sync::{Arc, Mutex};

        let _test_guard = super::super::process::TEST_PROCESS_LOCK.lock().await;
        #[cfg(windows)]
        let mut command = {
            use std::os::windows::process::CommandExt;
            let mut command = std::process::Command::new("cmd.exe");
            command
                .creation_flags(0x08000000)
                .args(["/D", "/C", "set /p token="]);
            command
        };
        #[cfg(unix)]
        let mut command = {
            use std::os::unix::process::CommandExt;
            let mut command = std::process::Command::new("sh");
            command.args(["-c", "read -r token"]).process_group(0);
            command
        };
        let child = Arc::new(Mutex::new(
            command.stdin(std::process::Stdio::piped()).spawn().unwrap(),
        ));
        let owner = super::super::process::new_process_owner();
        let guard = super::super::process::PidGuard::set_child(&app_services.plugin, owner, &child);
        let process = super::super::process::active_plugin_process(&app_services.plugin,
            owner).unwrap();
        let terminated = terminate_registered_process(&app_services.plugin, owner, &process,
            |_| false);
        {
            let mut child = child.lock().unwrap();
            let _ = child.kill();
            child.wait().unwrap();
        }
        let failure = super::super::process::acquire_process_lock(&app_services.plugin).await;
        drop(guard);
        super::super::process::clear_process_cleanup_failed(&app_services.plugin, owner);
        assert!(!terminated);
        assert!(
            matches!(failure, Err(reason) if reason.starts_with("PNPM_PROBE_TREE_CLEANUP_FAILED:"))
        );
    }

    #[tokio::test]
    async fn forced_cancel_kills_hung_child_and_releases_pid_slot() {
        let app_services = AppServices::default();
        let _test_guard = super::super::process::TEST_PROCESS_LOCK.lock().await;
        let mut child = spawn_hung_child();
        let pid = child.id();
        let owner = super::super::process::new_process_owner();
        let guard = super::super::process::PidGuard::set(&app_services.plugin, owner, pid);

        assert_eq!(super::super::process::active_plugin_pid(&app_services.plugin, owner),
            Some(pid));
        assert!(terminate_owned_install(&app_services.plugin, owner).await);

        let exited = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if child.try_wait().unwrap().is_some() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
        })
        .await;
        assert!(exited.is_ok(), "hung plugin child should be force-killed");

        drop(guard);
        assert_eq!(super::super::process::active_plugin_pid(&app_services.plugin, owner), None);
    }

    #[tokio::test]
    async fn cancelling_a_registered_process_marks_the_shared_cancel_flag() {
        let app_services = AppServices::default();
        let _test_guard = super::super::process::TEST_PROCESS_LOCK.lock().await;
        let mut child = spawn_hung_child();
        let pid = child.id();
        let owner = super::super::process::new_process_owner();
        let guard = super::super::process::PidGuard::set(&app_services.plugin, owner, pid);
        let process = super::super::process::active_plugin_process(&app_services.plugin,
            owner).unwrap();
        assert!(!process.cancelled.load(Ordering::Relaxed));
        terminate_registered_process(&app_services.plugin, owner, &process, |_| true);
        assert!(process.cancelled.load(Ordering::Relaxed));
        let _ = child.kill();
        let _ = child.wait();
        drop(guard);
    }

    async fn cancel_signals_operation_waiting_before_process_registration() {
        let app_services = AppServices::default();
        let _test_guard = super::super::process::TEST_PROCESS_LOCK.lock().await;
        let owner = super::super::process::new_process_owner();
        let (_guard, mut cancel) = super::super::process::register_install_cancel(&
            app_services.plugin, owner);

        assert!(terminate_active_install(&app_services.plugin).await);
        tokio::time::timeout(std::time::Duration::from_secs(1), cancel.changed())
            .await
            .unwrap()
            .unwrap();

        assert!(*cancel.borrow());
        assert_eq!(super::super::process::active_plugin_pid(&app_services.plugin, owner), None);
    }

    /// issue #1604 回归：`taskkill /T` 找不到目标（退出码 128）且进程确实已退出，
    /// 必须算「清理已确认」。判成失败会让 `PNPM_PROBE_TREE_CLEANUP_FAILED` 永久
    /// fail-closed，之后每次插件安装与启动都被挡死。
    #[cfg(windows)]
    #[test]
    fn taskkill_not_found_for_an_exited_target_confirms_cleanup() {
        assert!(taskkill_confirms_cleanup(
            Some(TASKKILL_TARGET_MISSING),
            || true
        ));
    }

    #[cfg(windows)]
    #[test]
    fn taskkill_failures_stay_unconfirmed() {
        assert!(taskkill_confirms_cleanup(Some(0), || false));
        assert!(!taskkill_confirms_cleanup(
            Some(TASKKILL_TARGET_MISSING),
            || false
        ));
        assert!(!taskkill_confirms_cleanup(Some(1), || true));
        assert!(!taskkill_confirms_cleanup(None, || true));
    }

    #[cfg(windows)]
    #[test]
    fn terminate_pid_tree_confirms_a_target_that_already_exited() {
        use std::os::windows::process::CommandExt;
        let mut child = std::process::Command::new("cmd.exe")
            .creation_flags(0x08000000)
            .args(["/D", "/C", "exit 0"])
            .spawn()
            .unwrap();
        let pid = child.id();
        let started = std::time::Instant::now();
        while child.try_wait().unwrap().is_none() {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(10),
                "test child did not exit"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            terminate_pid_tree(pid),
            "a probe that exited on its own must count as confirmed cleanup"
        );
    }
}
