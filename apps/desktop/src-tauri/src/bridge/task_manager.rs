use super::error::IpcError;
use crate::app_services::{AppServices, ensure_services};
use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::Serialize;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
#[cfg(not(windows))]
use std::sync::OnceLock;
use tauri::Manager;

use crate::service::workflow;

/// 进程归类：序列化为小写字符串，specta 生成字面量联合与前端旧手写类型对齐。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "lowercase")]
pub enum TaskProcessKind {
    Desktop,
    Harness,
    Child,
}

#[derive(Clone, Serialize, specta::Type)]
pub struct TaskManagerProcess {
    pid: u32,
    parent_pid: Option<u32>,
    name: String,
    kind: TaskProcessKind,
    cpu_percent: Option<f32>,
    memory_bytes: u64,
    run_time: u64,
    start_time: u64,
    can_end: bool,
}

type ProcessIdentity = (u32, u64);

struct CpuSample {
    total_ms: u64,
    percent: Option<f32>,
}

#[derive(Default)]
pub(crate) struct Monitor {
    system: System,
    sampled_at: Option<Instant>,
    cpu_samples: HashMap<ProcessIdentity, CpuSample>,
}

#[cfg(windows)]
fn logical_cores() -> usize {
    use windows_sys::Win32::System::Threading::{ALL_PROCESSOR_GROUPS, GetActiveProcessorCount};

    // SAFETY: ALL_PROCESSOR_GROUPS 是系统支持的查询参数，无需传入指针或句柄。
    unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) as usize }
}

#[cfg(not(windows))]
fn logical_cores() -> usize {
    use sysinfo::{CpuRefreshKind, RefreshKind};

    static CORES: OnceLock<usize> = OnceLock::new();
    *CORES.get_or_init(|| {
        System::new_with_specifics(RefreshKind::nothing().with_cpu(CpuRefreshKind::nothing()))
            .cpus()
            .len()
    })
}

fn cpu_percent(previous_ms: u64, current_ms: u64, elapsed: Duration, cores: usize) -> Option<f32> {
    if elapsed.is_zero() || cores == 0 {
        return None;
    }
    let used_ms = current_ms.saturating_sub(previous_ms) as f64;
    Some((used_ms / (elapsed.as_secs_f64() * 1000.0) * 100.0 / cores as f64) as f32)
}

fn monitor<R: tauri::Runtime>(
    app: &crate::AppHandle<R>,
) -> tauri::State<'_, AppServices> {
    ensure_services(app)
}

fn ensure_shell(webview: &crate::Webview) -> Result<(), String> {
    crate::desktop::window::require_shell(webview)
        .map_err(|error| format!("TASK_MANAGER_ORIGIN: {error}"))
}

fn descends_from(pid: u32, root: u32, parents: &HashMap<u32, (Option<u32>, u64)>) -> bool {
    let mut current = pid;
    for _ in 0..parents.len() {
        if current == root {
            return true;
        }
        let Some(&(Some(parent), started)) = parents.get(&current) else {
            return false;
        };
        let Some(&(_, parent_started)) = parents.get(&parent) else {
            return false;
        };
        if parent == current || parent_started > started {
            return false;
        }
        current = parent;
    }
    false
}

fn process_kind(
    pid: u32,
    desktop: u32,
    harness: Option<u32>,
    parents: &HashMap<u32, (Option<u32>, u64)>,
) -> Option<(TaskProcessKind, bool)> {
    if !descends_from(pid, desktop, parents) {
        return None;
    }
    if pid == desktop {
        return Some((TaskProcessKind::Desktop, false));
    }
    if Some(pid) == harness {
        return Some((TaskProcessKind::Harness, false));
    }
    let can_end = harness.is_some_and(|root| descends_from(pid, root, parents));
    Some((TaskProcessKind::Child, can_end))
}

impl Monitor {
    fn refresh(&mut self) {
        if self
            .sampled_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
        {
            return;
        }
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .without_tasks()
                .with_cpu()
                .with_memory(),
        );
        let now = Instant::now();
        let elapsed = self.sampled_at.map(|at| now.duration_since(at));
        let cores = logical_cores();
        self.cpu_samples =
            self.system
                .processes()
                .values()
                .map(|process| {
                    let identity = (process.pid().as_u32(), process.start_time());
                    let total_ms = process.accumulated_cpu_time();
                    let percent = self.cpu_samples.get(&identity).zip(elapsed).and_then(
                        |(previous, elapsed)| {
                            cpu_percent(previous.total_ms, total_ms, elapsed, cores)
                        },
                    );
                    (identity, CpuSample { total_ms, percent })
                })
                .collect();
        self.sampled_at = Some(now);
    }

    fn rows(&self, desktop: u32, harness: Option<u32>) -> Vec<TaskManagerProcess> {
        let parents = self
            .system
            .processes()
            .values()
            .map(|process| {
                (
                    process.pid().as_u32(),
                    (process.parent().map(Pid::as_u32), process.start_time()),
                )
            })
            .collect();
        let mut rows: Vec<_> = self
            .system
            .processes()
            .values()
            .filter_map(|process| {
                let pid = process.pid().as_u32();
                let (kind, can_end) = process_kind(pid, desktop, harness, &parents)?;
                Some(TaskManagerProcess {
                    pid,
                    parent_pid: process.parent().map(Pid::as_u32),
                    name: process.name().to_string_lossy().into_owned(),
                    kind,
                    cpu_percent: self
                        .cpu_samples
                        .get(&(pid, process.start_time()))
                        .and_then(|sample| sample.percent),
                    memory_bytes: process.memory(),
                    run_time: process.run_time(),
                    start_time: process.start_time(),
                    can_end,
                })
            })
            .collect();
        rows.sort_by_key(|process| process.pid);
        rows
    }
}

fn validate_end(process: &TaskManagerProcess, start_time: u64) -> Result<(), String> {
    if start_time == 0 || process.start_time != start_time {
        return Err("TASK_MANAGER_STALE: process identity changed; refresh the list".into());
    }
    if !process.can_end {
        return Err("TASK_MANAGER_PROTECTED: only Harness child processes can be ended".into());
    }
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn get_task_manager_processes(
    webview: crate::Webview,
) -> Result<Vec<TaskManagerProcess>, IpcError> {
    ensure_shell(&webview)?;
    let ctx =
        workflow::instances::ProfileCtx::for_window(webview.app_handle(), webview.window().label());
    let app = webview.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let services = monitor(&app);
        let mut monitor = services
            .desktop
            .monitor
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        monitor.refresh();
        Ok(monitor.rows(std::process::id(), workflow::owned_process_pid(&ctx)))
    })
    .await
    .map_err(|error| format!("TASK_MANAGER_READ: {error}"))?
    .map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn end_task_manager_process(
    webview: crate::Webview,
    pid: u32,
    start_time: u64,
) -> Result<(), IpcError> {
    ensure_shell(&webview)?;
    let ctx =
        workflow::instances::ProfileCtx::for_window(webview.app_handle(), webview.window().label());
    let _transition = workflow::acquire_core_transition(&
        ensure_services(webview.app_handle()).workflow).await?;
    let app = webview.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut current = Monitor::default();
        current.refresh();
        let rows = current.rows(std::process::id(), workflow::owned_process_pid(&ctx));
        let row = rows.iter().find(|process| process.pid == pid)
            .ok_or("TASK_MANAGER_MISSING: process exited or no longer belongs to this app")?;
        validate_end(row, start_time)?;
        let process = current.system.process(Pid::from_u32(pid))
            .ok_or("TASK_MANAGER_MISSING: process exited")?;
        if !process.kill() {
            return Err(
                "TASK_MANAGER_END: could not end the process; it may have exited or access was denied"
                    .into(),
            );
        }
        let services = monitor(&app);
        *services
            .desktop
            .monitor
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Monitor::default();
        Ok(())
    })
    .await
    .map_err(|error| format!("TASK_MANAGER_END: {error}"))?
    .map_err(IpcError::from_legacy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_processes_to_the_app_and_protects_service_and_shell() {
        let parents = HashMap::from([
            (10, (Some(1), 100)),
            (20, (Some(10), 101)),
            (30, (Some(20), 102)),
            (40, (Some(30), 103)),
            (50, (Some(10), 104)),
            (60, (Some(1), 104)),
        ]);
        assert_eq!(
            process_kind(10, 10, Some(20), &parents),
            Some((TaskProcessKind::Desktop, false))
        );
        assert_eq!(
            process_kind(20, 10, Some(20), &parents),
            Some((TaskProcessKind::Harness, false))
        );
        assert_eq!(
            process_kind(40, 10, Some(20), &parents),
            Some((TaskProcessKind::Child, true))
        );
        assert_eq!(
            process_kind(50, 10, Some(20), &parents),
            Some((TaskProcessKind::Child, false))
        );
        assert_eq!(process_kind(60, 10, Some(20), &parents), None);
        assert_eq!(process_kind(40, 10, None, &parents), Some((TaskProcessKind::Child, false)));
    }

    #[test]
    fn excludes_reused_parents_missing_parents_and_cycles() {
        let parents = HashMap::from([
            (10, (None, 100)),
            (20, (Some(10), 99)),
            (30, (Some(99), 102)),
            (40, (Some(50), 103)),
            (50, (Some(40), 103)),
        ]);
        for pid in [20, 30, 40, 50, 99] {
            assert!(!descends_from(pid, 10, &parents));
        }
        assert!(!descends_from(1, 10, &HashMap::new()));
    }

    #[test]
    fn rejects_stale_identity_and_protected_processes() {
        let mut process = TaskManagerProcess {
            pid: 30,
            parent_pid: Some(20),
            name: "worker".into(),
            kind: TaskProcessKind::Child,
            cpu_percent: None,
            memory_bytes: 0,
            run_time: 1,
            start_time: 102,
            can_end: true,
        };
        assert!(
            validate_end(&process, 101)
                .unwrap_err()
                .starts_with("TASK_MANAGER_STALE:")
        );
        assert!(
            validate_end(&process, 0)
                .unwrap_err()
                .starts_with("TASK_MANAGER_STALE:")
        );
        assert_eq!(validate_end(&process, 102), Ok(()));
        process.can_end = false;
        assert!(
            validate_end(&process, 102)
                .unwrap_err()
                .starts_with("TASK_MANAGER_PROTECTED:")
        );
    }

    #[test]
    fn reads_real_current_process_without_exposing_other_processes() {
        let mut monitor = Monitor::default();
        monitor.refresh();
        let rows = monitor.rows(std::process::id(), None);
        let desktop = rows
            .iter()
            .find(|process| process.pid == std::process::id())
            .unwrap();
        assert_eq!(desktop.kind, TaskProcessKind::Desktop);
        assert!(desktop.memory_bytes > 0);
        assert!(desktop.start_time > 0);
        assert_eq!(desktop.cpu_percent, None);
        assert!(rows.iter().all(|process| !process.can_end));
    }

    #[cfg(windows)]
    #[test]
    fn uses_logical_processors_from_all_windows_groups() {
        use windows_sys::Win32::System::Threading::{
            GetActiveProcessorCount, GetActiveProcessorGroupCount,
        };

        // SAFETY: 仅查询系统拓扑，组号来自系统报告的有效范围。
        let expected = unsafe {
            (0..GetActiveProcessorGroupCount())
                .map(|group| GetActiveProcessorCount(group) as usize)
                .sum::<usize>()
        };
        assert!(expected > 0);
        assert_eq!(logical_cores(), expected);
    }

    #[test]
    fn normalizes_cpu_to_all_logical_cores() {
        let elapsed = Duration::from_secs(1);
        assert_eq!(cpu_percent(1_000, 1_500, elapsed, 8), Some(6.25));
        assert_eq!(cpu_percent(1_000, 9_000, elapsed, 8), Some(100.0));
        assert_eq!(cpu_percent(1_500, 1_000, elapsed, 8), Some(0.0));
        assert_eq!(cpu_percent(0, 500, Duration::ZERO, 8), None);
        assert_eq!(cpu_percent(0, 500, elapsed, 0), None);
    }

    #[test]
    fn reports_cpu_after_two_samples_even_when_the_dialog_was_idle() {
        let mut monitor = Monitor::default();
        monitor.refresh();
        monitor.sampled_at = Some(Instant::now() - Duration::from_secs(11));
        monitor.refresh();
        let pid = std::process::id();
        let rows = monitor.rows(pid, None);
        let desktop = rows.iter().find(|process| process.pid == pid).unwrap();
        let usage = desktop.cpu_percent.expect("second sample has a baseline");
        assert!((0.0..=100.0).contains(&usage), "unexpected cpu: {usage}");
    }
}
