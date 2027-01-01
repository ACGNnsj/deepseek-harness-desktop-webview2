use super::*;

/// Harness 根进程退出事件载荷。退出码在 Unix 被信号终止或系统查询失败时为空。
#[derive(Clone, Debug, serde::Serialize, PartialEq, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct HarnessProcessExitedPayload {
    pub pid: u32,
    pub exit_code: Option<i64>,
}

/// 结束进程后等待端口回落的上限（正常情况毫秒级返回，只有真占用才等到上限）。
pub const PORT_RELEASE_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);

/// 启动守卫：并发调用 `launch` 时只允许一个真正拉起 dsh 进程
pub fn launch_guard(ctx: &ProfileCtx) -> Arc<AtomicBool> {
    Arc::clone(&ctx.instance().launching)
}

/// 当前进程内由桌面端创建的 Harness 根进程（PID + Windows 句柄）。
///
/// PID 与句柄装在同一把锁的可选值里：`take()` 一次性成对取出，保证
/// 「PID 清空」与「句柄关闭」之间不存在跨原子竞态（WARN-6）。历史上 PID/句柄
/// 分两个 `Atomic*` 存储，`stop` 读 PID 与监视线程清句柄之间有微窗口可能导致
/// 漏杀或重复 close。
#[derive(Clone)]
pub struct OwnedProcess {
    pub pid: u32,
    #[cfg(target_os = "linux")]
    pub start_time: Option<String>,
    #[cfg(windows)]
    pub handle: Arc<OwnedHandle>,
}

impl OwnedProcess {
    /// 认领一个已脱离本进程的 Harness（Unix 只有 PID；Windows 需要进程句柄，
    /// 不在此路径认领）。Linux 还保存启动时间，防止 PID 复用后误认或误杀。
    pub fn adopted(pid: u32, start_time: Option<String>) -> Option<Self> {
        #[cfg(windows)]
        {
            let _ = (pid, start_time);
            None
        }
        #[cfg(target_os = "linux")]
        {
            Some(Self {
                pid,
                start_time: Some(start_time?),
            })
        }
        #[cfg(all(unix, not(target_os = "linux")))]
        {
            let _ = start_time;
            Some(Self { pid })
        }
    }

    pub fn matches_identity(&self, pid: u32, start_time: Option<&str>) -> bool {
        if self.pid != pid {
            return false;
        }
        #[cfg(target_os = "linux")]
        {
            self.start_time.as_deref() == start_time
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = start_time;
            true
        }
    }
}

/// 本次启动是否已按 dsh 入口路径清扫过历史残留。
///
/// 启动期的两处清扫（setup 的 sweep_orphan_harness 与 launch 前的那次）读的是同一份
/// 进程快照：两次之间没有任何进程由本应用拉起，结论不会变化，而 Windows 上一次全量
/// 枚举约 0.3–0.6s，重复执行纯属浪费启动时间。
/// 取用一次清扫机会：本次启动已清扫过时返回 false，调用方跳过重复清扫。
///
/// 先取后清，并发调用里只有一个真正执行。
pub fn take_startup_sweep(app: &crate::AppHandle) -> bool {
    let services = ensure_services(app);
    !services
        .workflow
        .startup_sweep_done
        .swap(true, Ordering::SeqCst)
}

pub fn retry_startup_sweep(app: &crate::AppHandle) {
    let services = ensure_services(app);
    services
        .workflow
        .startup_sweep_done
        .store(false, Ordering::SeqCst);
}

pub fn register_owned_process<T>(
    ctx: &ProfileCtx,
    previous_pid: Option<u32>,
    spawn: impl FnOnce() -> Result<(OwnedProcess, T), String>,
) -> Result<Option<T>, String> {
    register_owned_process_at(
        ctx.instance(),
        super::super::instances::registration_gate(),
        previous_pid,
        spawn,
    )
}

pub fn register_owned_process_at<T>(
    instance: &super::super::instances::Instance,
    shutdown: &std::sync::Mutex<bool>,
    previous_pid: Option<u32>,
    spawn: impl FnOnce() -> Result<(OwnedProcess, T), String>,
) -> Result<Option<T>, String> {
    let shutdown = shutdown.lock().unwrap_or_else(|error| error.into_inner());
    let mut guard = instance.process.lock().unwrap_or_else(|e| e.into_inner());
    if *shutdown
        || !instance.launching.load(Ordering::SeqCst)
        || guard.as_ref().map(|process| process.pid) != previous_pid
    {
        return Ok(None);
    }
    instance.reset_launch_url();
    let (owned, value) = match spawn() {
        Ok(spawned) => spawned,
        Err(error) => {
            instance.reset_launch_url();
            return Err(error);
        }
    };
    *guard = Some(owned);
    Ok(Some(value))
}

pub fn take_owned_process(ctx: &ProfileCtx) -> Option<OwnedProcess> {
    let instance = ctx.instance();
    let mut guard = instance.process.lock().unwrap_or_else(|e| e.into_inner());
    instance.launching.store(false, Ordering::SeqCst);
    instance.reset_launch_url();
    guard.take()
}

/// 纯函数部分：便于单测，不触碰全局状态。
#[cfg(test)]
pub fn take_owned_process_if_matching(
    owned: &mut Option<OwnedProcess>,
    pid: u32,
) -> Option<OwnedProcess> {
    if owned.as_ref().map(|p| p.pid) == Some(pid) {
        owned.take()
    } else {
        None
    }
}

pub struct LaunchGuard(pub Arc<AtomicBool>);

impl Drop for LaunchGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// 核心目录操作互斥锁：统一串行化「切换目录」与「启动并登记进程」两个临界区。
///
/// 不能只用一个布尔守卫：两个并发切换可能互相覆盖/清除状态，且 launch 在检查
/// 守卫与登记进程之间仍存在窗口。使用同一把 Tokio mutex 后，切换从停服到目录
/// 互换完成、launch 从最终状态检查到进程登记均保持互斥，避免 Harness 进程在
/// `dependencies/dsh` 目录交换期间加载 DLL 并产生 Windows os error 32。
pub fn core_transition_lock(
    services: &WorkflowServices,
) -> &Arc<tokio::sync::Mutex<()>> {
    &services.core_transition_lock
}

/// 获取核心目录操作互斥锁。交互调用方短等后失败，安装路径用长等版本：
/// 完整核心安装合法占用数分钟，但不能让界面操作跟着挂 10 分钟。
pub async fn acquire_core_transition(
    services: &WorkflowServices,
) -> Result<tokio::sync::OwnedMutexGuard<()>, String> {
    acquire_core_transition_within(services, std::time::Duration::from_secs(15)).await
}

/// 非阻塞获取核心目录操作互斥锁：已被切换/安装占用时立即失败。
///
/// 供一键清理这类慢删除使用——拿不到锁说明正有核心切换在进行，
/// 目标槽位可能即将激活，快速失败让用户稍后再试，也不让清理删除长占锁。
pub fn try_acquire_core_transition(
    services: &WorkflowServices,
) -> Result<tokio::sync::OwnedMutexGuard<()>, String> {
    Arc::clone(core_transition_lock(services))
        .try_lock_owned()
        .map_err(|_| "CORE_TRANSITION_BUSY: another core operation is in progress".to_string())
}

pub async fn acquire_core_transition_for_install(
    services: &WorkflowServices,
) -> Result<tokio::sync::OwnedMutexGuard<()>, String> {
    acquire_core_transition_within(services, std::time::Duration::from_secs(600)).await
}

pub async fn acquire_core_transition_within(
    services: &WorkflowServices,
    timeout: std::time::Duration,
) -> Result<tokio::sync::OwnedMutexGuard<()>, String> {
    tokio::time::timeout(timeout, Arc::clone(core_transition_lock(services)).lock_owned())
        .await
        .map_err(|error| {
            format!(
                "CORE_TRANSITION_TIMEOUT: timed out after {} seconds waiting for core transition lock: {error}",
                timeout.as_secs()
            )
        })
}

/// 是否持有 Harness 进程。与其它访问器一致：锁被毒化（panic 残留）时取回
/// 毒化守卫继续读取，而不是把「已登记进程」误报为「无」。
pub fn has_owned_process(ctx: &ProfileCtx) -> bool {
    ctx.instance()
        .process
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some()
}

/// 原子核对「当前持有托管进程」后把状态提升为 Running（不覆盖 Installing），返回是否转换。
/// 与 `on_owned_process_exit_if` 等同序持锁：先 process 再 status，避免进程被认领/回收
/// 交错时用过期判断覆盖新状态。
pub fn promote_running_if_owned(ctx: &ProfileCtx) -> bool {
    let instance = ctx.instance();
    let process = instance.process.lock().unwrap_or_else(|e| e.into_inner());
    if process.is_none() {
        return false;
    }
    status::transition_if(
        ctx,
        |current| *current != status::Status::Running && *current != status::Status::Installing,
        status::Status::Running,
    )
}

/// 原子核对「当前没有托管进程」且状态仍为 Running 时置为 Stopped，返回是否转换。
/// 无进程判断与状态转换在同一把 process 锁内完成：`adopt_existing` 也先持该锁登记
/// 进程再置 Running，因此不会出现认领完成后被巡检误置 Stopped 的窗口。
pub fn stop_if_no_owned_process(ctx: &ProfileCtx) -> bool {
    let instance = ctx.instance();
    let process = instance.process.lock().unwrap_or_else(|e| e.into_inner());
    if process.is_some() {
        return false;
    }
    status::transition_if(
        ctx,
        |current| *current == status::Status::Running,
        status::Status::Stopped,
    )
}

pub fn owned_process_pid(ctx: &ProfileCtx) -> Option<u32> {
    ctx.instance()
        .process
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .map(|process| process.pid)
}
pub fn owned_harness_pids() -> Vec<u32> {
    super::super::instances::all_contexts()
        .into_iter()
        .filter_map(|ctx| owned_process_pid(&ctx))
        .collect()
}

/// 处理「持有的 dsh 进程退出」这一事实（由退出监视线程与健康检查 tick 共用）：
///
/// - 仅当退出的 PID 仍是当前登记的那个进程时才清空持有（按 pid 匹配），
///   PID/句柄作为整体成对取出——杜绝「读 PID」与「清句柄」
///   之间的跨原子竞态（WARN-6），也杜绝旧监视线程误清新启动进程的登记；
/// - 匹配成功后无条件回落到 Stopped——进程可能在 Starting 或 Running 阶段
///   退出，任何情况下都不能继续广播一个已经失效的运行状态（WARN-5）。
///
/// 幂等：多次调用只会生效一次，后续调用返回 None。
#[cfg(test)]
pub fn on_owned_process_exit<R: tauri::Runtime>(
    ctx: &ProfileCtx,
    app_handle: &AppHandle<R>,
    pid: u32,
    exit_code: impl FnOnce(&OwnedProcess) -> Option<i64>,
) -> Option<OwnedProcess> {
    on_owned_process_exit_at(ctx, pid, exit_code, |payload| {
        status::emit_status(ctx, app_handle);
        ctx.emit_event(app_handle, crate::bridge::events::HarnessProcessExited(payload));
    })
}

/// Unix 信号终止编码成负退出码（issue #1490），与 split_exit_code 成对；
/// 信号号永不为负，因此可安全与普通退出码区分。
#[cfg_attr(windows, allow(dead_code))] // 仅 Unix 启动监视使用
pub fn signal_exit_code(signal: i32) -> i64 {
    -i64::from(signal)
}

/// 还原 signal_exit_code 的编码：退出码仍按原有约定为空，信号只用于日志诊断。
pub fn split_exit_code(code: Option<i64>) -> (Option<i64>, Option<i32>) {
    match code {
        Some(code) if code < 0 => (None, i32::try_from(-code).ok()),
        code => (code, None),
    }
}

/// 信号号 → 可检索的日志描述（如 SIGSEGV (signal 11)），未知信号只报编号。
pub fn signal_description(signal: i32) -> String {
    let name = match signal {
        2 => "SIGINT",
        3 => "SIGQUIT",
        4 => "SIGILL",
        5 => "SIGTRAP",
        6 => "SIGABRT",
        7 => "SIGBUS",
        8 => "SIGFPE",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        13 => "SIGPIPE",
        14 => "SIGALRM",
        15 => "SIGTERM",
        _ => return format!("signal {signal}"),
    };
    format!("{name} (signal {signal})")
}

pub fn on_owned_process_exit_at(
    ctx: &ProfileCtx,
    pid: u32,
    exit_code: impl FnOnce(&OwnedProcess) -> Option<i64>,
    notify: impl FnOnce(HarnessProcessExitedPayload),
) -> Option<OwnedProcess> {
    on_owned_process_exit_if(ctx, |owned| owned.pid == pid, |_| {}, exit_code, notify)
}

pub fn on_owned_process_exit_if(
    ctx: &ProfileCtx,
    matches: impl FnOnce(&OwnedProcess) -> bool,
    on_owned: impl FnOnce(&OwnedProcess),
    exit_code: impl FnOnce(&OwnedProcess) -> Option<i64>,
    notify: impl FnOnce(HarnessProcessExitedPayload),
) -> Option<OwnedProcess> {
    let (owned, exit_code) = {
        let instance = ctx.instance();
        let mut guard = instance
            .process
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if !guard.as_ref().is_some_and(matches) {
            return None;
        }
        let owned = guard.take()?;
        instance.reset_launch_url();
        on_owned(&owned);
        // issue #1075：报告路径落盘前不让健康探测观察到 ownership 丢失。
        let exit_code = exit_code(&owned);
        *instance
            .status
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = status::Status::Stopped;
        (owned, exit_code)
    };

    let (exit_code, signal) = split_exit_code(exit_code);
    super::super::instances::record_process_exit(
        ctx,
        super::super::instances::ProcessExit {
            pid: owned.pid,
            exit_code,
        },
    );
    if let Some(code) = exit_code {
        log::warn!(
            "Owned Harness process {} exited with code {code}; resetting status to Stopped",
            owned.pid
        );
        if code == 1 {
            log::error!(
                "HARNESS_STARTUP_FAILED: Harness exited with code 1 shortly after launch; \
                 this typically indicates native binding issues or incompatible core version; \
                 check system logs and consider switching to app-bundled core or updating dsh"
            );
        } else if code == 134 {
            log::warn!(
                "HARNESS_HEAP_OOM: Harness aborted (code 134 / SIGABRT); an exhausted V8 heap \
                 limit is the common cause — raise the service memory limit in Settings"
            );
        }
    } else if let Some(signal) = signal {
        log::warn!(
            "Owned Harness process {} terminated by {}; resetting status to Stopped",
            owned.pid,
            signal_description(signal)
        );
    } else {
        log::warn!(
            "Owned Harness process {} exited (exit code unavailable); resetting status to Stopped",
            owned.pid
        );
    }

    notify(HarnessProcessExitedPayload {
        pid: owned.pid,
        exit_code,
    });
    Some(owned)
}
