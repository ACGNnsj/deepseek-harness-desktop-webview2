//! dsh 子进程执行：启动 `dsh plugin` 进程并等待退出，输出逐行转发为事件。
//!
//! Windows 打包版是 GUI 进程（无控制台），直接以 CREATE_NO_WINDOW 启动会让
//! dsh 派生的子进程各建可见控制台窗口（黑窗闪烁），因此复用
//! `service/workflow/win_spawn` 的隐藏控制台方案并额外跟踪进程句柄以等待退出；
//! Unix 上直接以管道捕获标准输出/错误。

mod runner;
mod stream;
mod writer_lock;

#[cfg(test)]
mod tests;

pub(crate) use runner::{PNPM_CHILD_ENV_VARS, run_plugin_process};
pub(in crate::service::plugin) use stream::drain_captured;
pub(crate) use writer_lock::{
    PluginWriterLock, acquire_plugin_writer_lock, clear_orphan_plugin_writer_lock,
    plugin_writer_lock_path,
};

use crate::app_services::PluginServices;
use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 进程输出行事件载荷
#[derive(Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PreinstallLogPayload {
    pub line: String,
}

/// 当前正在运行的 `dsh plugin` 子进程 PID（无进行中安装时为 None）。
///
/// `cancel`（跨平台）用它结束安装进程树；安装结束/失败后必须复位，
/// 防止把「下一个安装」或无关进程误杀。
///
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct ProcessOwner(u64);

#[derive(Clone)]
pub(crate) struct ActivePluginProcess {
    pub(crate) pid: u32,
    pub(crate) child: Option<Arc<Mutex<std::process::Child>>>,
    pub(crate) cancelled: Arc<AtomicBool>,
}

pub(crate) const OPERATION_CANCELLED_PREFIX: &str = "PLUGIN_OPERATION_CANCELLED:";

static NEXT_PROCESS_OWNER: AtomicU64 = AtomicU64::new(1);
#[cfg(test)]
pub(crate) static TEST_PROCESS_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn active_pid_lock(
    services: &PluginServices,
) -> &Mutex<HashMap<ProcessOwner, ActivePluginProcess>> {
    &services.active_pids
}

fn active_cancel_lock(
    services: &PluginServices,
) -> &Mutex<HashMap<ProcessOwner, tokio::sync::watch::Sender<bool>>> {
    &services.active_install_cancels
}

fn cleanup_failure_sender(
    services: &PluginServices,
) -> &tokio::sync::watch::Sender<Option<(ProcessOwner, String)>> {
    &services.cleanup_failure
}

pub(crate) fn new_process_owner() -> ProcessOwner {
    ProcessOwner(NEXT_PROCESS_OWNER.fetch_add(1, Ordering::Relaxed))
}

pub(crate) struct InstallCancelGuard {
    owner: ProcessOwner,
    cancels: crate::app_services::ActiveInstallCancels,
}

pub(crate) fn register_install_cancel(
    services: &PluginServices,
    owner: ProcessOwner,
) -> (InstallCancelGuard, tokio::sync::watch::Receiver<bool>) {
    let (sender, receiver) = tokio::sync::watch::channel(false);
    active_cancel_lock(services)
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(owner, sender);
    (
        InstallCancelGuard {
            owner,
            cancels: Arc::clone(&services.active_install_cancels),
        },
        receiver,
    )
}

impl Drop for InstallCancelGuard {
    fn drop(&mut self) {
        self.cancels
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.owner);
    }
}

pub(crate) fn cancel_waiting_installs(
    services: &PluginServices,
) -> bool {
    let cancels = active_cancel_lock(services)
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let signalled = !cancels.is_empty();
    for sender in cancels.values() {
        let _ = sender.send(true);
    }
    signalled
}

pub(crate) fn active_plugin_pid(
    services: &PluginServices,
    owner: ProcessOwner,
) -> Option<u32> {
    active_plugin_process(services, owner).map(|process| process.pid)
}

pub(crate) fn active_plugin_process(
    services: &PluginServices,
    owner: ProcessOwner,
) -> Option<ActivePluginProcess> {
    active_pid_lock(services)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&owner)
        .cloned()
}

pub(crate) fn active_plugin_processes(
    services: &PluginServices,
) -> Vec<(ProcessOwner, ActivePluginProcess)> {
    active_pid_lock(services)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(owner, process)| (*owner, process.clone()))
        .collect()
}

#[cfg(windows)]
pub(crate) fn plugin_process_has_exited(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    const SYNCHRONIZE_ACCESS: u32 = 0x0010_0000;
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE_ACCESS,
            0,
            pid,
        )
    };
    if handle.is_null() {
        return std::io::Error::last_os_error().raw_os_error() == Some(87);
    }
    let wait = unsafe { WaitForSingleObject(handle, 0) };
    unsafe { CloseHandle(handle) };
    wait == 0
}

#[cfg(not(windows))]
pub(crate) fn plugin_process_has_exited(pid: u32) -> bool {
    let mut status = 0;
    let waited = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) };
    if waited == pid as libc::pid_t {
        return true;
    }
    if waited == 0 {
        return false;
    }
    let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
    result != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}


pub(crate) fn process_cleanup_failure(
    services: &PluginServices,
    owner: ProcessOwner,
) -> Option<String> {
    cleanup_failure_sender(services)
        .borrow()
        .as_ref()
        .filter(|(active, _)| *active == owner)
        .map(|(_, reason)| reason.clone())
}

pub(crate) fn is_process_cleanup_failure(error: &str) -> bool {
    let mut error = error;
    loop {
        if [
            // 不能整段匹配 `PNPM_PROBE_`：锁被正常安装占住时的 `PNPM_PROBE_LOCK_TIMEOUT`
            // 只是竞争，不代表上一次清理未确认。
            "PNPM_PROBE_TREE_CLEANUP_FAILED:",
            "PNPM_PROBE_CLEANUP_",
            "PLUGIN_PROCESS_",
            "PREINSTALL_WAIT:",
            "INTERNAL_PLUGIN_PROCESS_REAP_TIMEOUT:",
            "INTERNAL_PLUGIN_ENSURE_DROPPED:",
        ]
        .iter()
        .any(|prefix| error.starts_with(prefix))
        {
            return true;
        }
        let Some(inner) = error.strip_prefix("INTERNAL_PLUGIN_INSTALL_FAILED: ") else {
            return false;
        };
        error = inner;
    }
}

pub(crate) fn is_internal_plugin_startup_failure(error: &str) -> bool {
    let mut error = error;
    loop {
        if is_process_cleanup_failure(error)
            || [
                "PLUGIN_POLICY_BLOCKED:",
                "PLUGIN_VERSION_INCOMPATIBLE:",
                "INTERNAL_PLUGIN_INSTALL_TIMEOUT:",
                "INTERNAL_PLUGIN_INSTALL_CANCELLED:",
                "INTERNAL_PLUGIN_REDIRECTION_TRUST_ENFORCED:",
            ]
            .iter()
            .any(|prefix| error.starts_with(prefix))
        {
            return true;
        }
        let Some(inner) = error.strip_prefix("INTERNAL_PLUGIN_INSTALL_FAILED: ") else {
            return false;
        };
        error = inner;
    }
}

pub(crate) fn mark_process_cleanup_failed(
    services: &PluginServices,
    owner: ProcessOwner,
    reason: String,
) {
    cleanup_failure_sender(services).send_if_modified(|failure| {
        if failure.as_ref().is_some_and(|(active, current)| {
            *active == owner && current.starts_with("PNPM_PROBE_TREE_CLEANUP_FAILED:")
        }) {
            return false;
        }
        *failure = Some((owner, reason));
        true
    });
}

pub(crate) fn clear_process_cleanup_failed(
    services: &PluginServices,
    owner: ProcessOwner,
) {
    cleanup_failure_sender(services).send_if_modified(|failure| {
        if failure.as_ref().is_some_and(|(active, _)| *active == owner) {
            *failure = None;
            true
        } else {
            false
        }
    });
}

pub(crate) fn release_process_cleanup(
    services: &PluginServices,
    owner: ProcessOwner,
    pid_guard: PidGuard,
    process_guard: tokio::sync::OwnedMutexGuard<()>,
) {
    clear_process_cleanup_failed(services, owner);
    drop(pid_guard);
    drop(process_guard);
}

pub(crate) async fn acquire_process_lock(
    services: &PluginServices,
) -> Result<tokio::sync::OwnedMutexGuard<()>, String> {
    let lock = Arc::clone(&services.process_lock);
    let mut cleanup_failure = cleanup_failure_sender(services).subscribe();
    loop {
        if let Some((_, reason)) = cleanup_failure.borrow().as_ref() {
            return Err(reason.clone());
        }
        tokio::select! {
            guard = lock.clone().lock_owned() => {
                if let Some((_, reason)) = cleanup_failure.borrow().as_ref() {
                    drop(guard);
                    return Err(reason.clone());
                }
                return Ok(guard);
            }
            changed = cleanup_failure.changed() => {
                if changed.is_err() {
                    return Err(
                        "PLUGIN_PROCESS_COORDINATOR_DROPPED: cleanup coordinator ended unexpectedly"
                            .to_string(),
                    );
                }
            }
        }
    }
}

pub(crate) async fn acquire_operation_lock(
    services: &PluginServices,
) -> Result<tokio::sync::OwnedMutexGuard<()>, String> {
    let operation = Arc::clone(&services.operation_lock).lock_owned().await;
    // 取消调用方后，阻塞线程仍可能持有正在写档案的子进程。
    drop(acquire_process_lock(services).await?);
    Ok(operation)
}

/// 记录/清除当前安装进程 PID（guard-drop 模式，作用域结束自动复位）。
pub(crate) struct PidGuard {
    owner: ProcessOwner,
    pid: u32,
    cancelled: Arc<AtomicBool>,
    active_pids: crate::app_services::ActivePluginPids,
}

impl PidGuard {
    pub(crate) fn set(
        services: &PluginServices,
        owner: ProcessOwner,
        pid: u32,
    ) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        active_pid_lock(services)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(owner, ActivePluginProcess {
                pid,
                child: None,
                cancelled: cancelled.clone(),
            });
        Self {
            owner,
            pid,
            cancelled,
            active_pids: Arc::clone(&services.active_pids),
        }
    }

    pub(crate) fn set_child(
        services: &PluginServices,
        owner: ProcessOwner,
        child: &Arc<Mutex<std::process::Child>>,
    ) -> Self {
        let pid = child.lock().unwrap_or_else(|error| error.into_inner()).id();
        let cancelled = Arc::new(AtomicBool::new(false));
        active_pid_lock(services)
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(
                owner,
                ActivePluginProcess {
                    pid,
                    child: Some(child.clone()),
                    cancelled: cancelled.clone(),
                },
            );
        Self {
            owner,
            pid,
            cancelled,
            active_pids: Arc::clone(&services.active_pids),
        }
    }
}

impl Drop for PidGuard {
    fn drop(&mut self) {
        let mut active = self.active_pids.lock().unwrap_or_else(|e| e.into_inner());
        if active
            .get(&self.owner)
            .is_some_and(|process| process.pid == self.pid)
        {
            active.remove(&self.owner);
        }
    }
}

/// Windows 进程句柄包装：原始句柄是 `*mut c_void`（非 Send），
/// 但 `WaitForSingleObject`/`GetExitCodeProcess` 均为线程安全的系统调用，
/// 包一层以安全地移入 `spawn_blocking` 等待进程退出。
