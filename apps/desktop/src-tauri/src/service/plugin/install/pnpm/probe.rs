use super::*;

pub(crate) async fn pnpm_major_version_at_bounded(
    services: &PluginServices,
    pnpm: &Path,
    node: Option<&Path>,
    bin_dir: Option<&Path>,
    owner: ProcessOwner,
) -> Result<Option<u32>, String> {
    let command = pnpm_probe_command(pnpm, &["--version"], node, bin_dir);
    let Some(output) = pnpm_probe_at_bounded(services, pnpm, command, owner).await? else {
        return Ok(None);
    };
    Ok(parse_pnpm_major_output(pnpm, &output))
}

/// 带进程锁、超时与回收监控地运行一次 pnpm 探测命令；失败时按「探测不可用」
/// 返回 `None`（调用方降级），只有清理未确认才 fail-closed 返回 `Err`。
pub(super) async fn pnpm_probe_at_bounded(
    services: &PluginServices,
    pnpm: &Path,
    command: std::process::Command,
    owner: ProcessOwner,
) -> Result<Option<std::process::Output>, String> {
    pnpm_probe_at_bounded_within(services, pnpm, command, owner, PNPM_PROBE_TIMEOUT).await
}

pub(super) async fn pnpm_probe_at_bounded_within(
    services: &PluginServices,
    pnpm: &Path,
    mut command: std::process::Command,
    owner: ProcessOwner,
    timeout: std::time::Duration,
) -> Result<Option<std::process::Output>, String> {
    let deadline = tokio::time::Instant::now() + timeout;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let process_guard = tokio::time::timeout_at(deadline, acquire_process_lock(services))
        .await
        .map_err(|_| {
            "PNPM_PROBE_LOCK_TIMEOUT: timed out waiting for the process lock".to_string()
        })??;
    let child = match command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            log_probe_fallback(pnpm, "spawn", error);
            return Ok(None);
        }
    };
    let child = Arc::new(Mutex::new(child));
    let pid_guard = PidGuard::set_child(services, owner, &child);
    let pending = ProbeCleanupPending {
        services: services.clone(),
        child,
        owner,
        _process_guard: process_guard,
        _pid_guard: pid_guard,
    };
    let pnpm = pnpm.to_path_buf();
    // 调用方取消只脱离等待；进程与守卫由独立任务持有到回收完成。
    tauri::async_runtime::spawn(async move {
        let child = pending.child.clone();
        let mut waiter =
            tauri::async_runtime::spawn_blocking(move || wait_for_probe_output(&child));
        let (reason, waiter) = match tokio::time::timeout_at(deadline, &mut waiter).await {
            Ok(Ok(Ok(output))) => {
                if let Some(reason) = super::super::super::process::process_cleanup_failure(&
                    pending.services, pending.owner)
                {
                    (reason, None)
                } else {
                    pending.release();
                    return Ok(Some(output));
                }
            }
            Ok(joined) => {
                let reason = match joined {
                    Ok(Err(error)) => format!("PNPM_PROBE_OUTPUT_FAILED: {error}"),
                    Err(error) => format!("PNPM_PROBE_WAIT_TASK_FAILED: {error}"),
                    Ok(Ok(_)) => unreachable!(),
                };
                (reason, None)
            }
            Err(_) => (
                format!(
                    "PNPM_PROBE_TIMEOUT: pnpm version probe exceeded {} seconds",
                    timeout.as_secs()
                ),
                Some(waiter),
            ),
        };
        cleanup_probe(pending, waiter, reason.clone()).await?;
        Ok(probe_timeout_or_fallback(&pnpm, reason))
    })
    .await
    .map_err(|error| format!("PNPM_PROBE_TASK_FAILED: {error}"))?
}

pub(super) struct ProbeCleanupPending {
    pub(super) services: PluginServices,
    pub(super) child: Arc<Mutex<std::process::Child>>,
    pub(super) owner: ProcessOwner,
    pub(super) _process_guard: tokio::sync::OwnedMutexGuard<()>,
    pub(super) _pid_guard: PidGuard,
}

impl ProbeCleanupPending {
    pub(super) fn release(self) {
        let Self {
            services,
            owner,
            _process_guard,
            _pid_guard,
            ..
        } = self;
        super::super::super::process::release_process_cleanup(&services, owner, _pid_guard,
            _process_guard);
    }
}

pub(super) fn wait_for_probe_output(
    child: &Arc<Mutex<std::process::Child>>,
) -> std::io::Result<std::process::Output> {
    let (stdout, stderr) = {
        let mut child = child.lock().unwrap_or_else(|error| error.into_inner());
        (child.stdout.take(), child.stderr.take())
    };
    std::thread::scope(|scope| {
        let stdout_reader = std::thread::Builder::new()
            .name("pnpm-probe-stdout".to_string())
            .spawn_scoped(scope, move || read_probe_pipe(stdout))?;
        let stderr_reader = std::thread::Builder::new()
            .name("pnpm-probe-stderr".to_string())
            .spawn_scoped(scope, move || read_probe_pipe(stderr))?;
        let stdout = stdout_reader
            .join()
            .map_err(|_| std::io::Error::other("pnpm version probe stdout reader panicked"))??;
        let stderr = stderr_reader
            .join()
            .map_err(|_| std::io::Error::other("pnpm version probe stderr reader panicked"))??;
        let status = loop {
            if let Some(status) = child
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .try_wait()?
            {
                break status;
            }
            std::thread::sleep(PNPM_PROBE_REAP_RETRY_INTERVAL);
        };
        Ok(std::process::Output {
            status,
            stdout,
            stderr,
        })
    })
}

use super::super::super::cancel::terminate_probe_tree;

pub(super) fn terminate_probe(
    child: &Arc<Mutex<std::process::Child>>,
    terminate_tree: fn(u32) -> bool,
) -> std::io::Result<()> {
    let mut child = child.lock().unwrap_or_else(|error| error.into_inner());
    // 同一锁内确认存活并强杀；waiter 不得先回收后再按可能复用的 PID 杀进程。
    if child.try_wait()?.is_none() {
        let tree_killed = terminate_tree(child.id());
        let root_killed = child.kill();
        if !tree_killed {
            return Err(std::io::Error::other(
                "PNPM_PROBE_TREE_CLEANUP_FAILED: pnpm version probe process tree termination was not confirmed",
            ));
        }
        if let Err(error) = root_killed
            && child.try_wait()?.is_none()
        {
            return Err(error);
        }
    }
    Ok(())
}

pub(super) async fn cleanup_probe(
    pending: ProbeCleanupPending,
    waiter: Option<tauri::async_runtime::JoinHandle<std::io::Result<std::process::Output>>>,
    reason: String,
) -> Result<(), String> {
    let mut cleanup = monitor_probe_cleanup(pending, waiter, reason, terminate_probe_tree);
    match tokio::time::timeout(PNPM_PROBE_CLEANUP_TIMEOUT, &mut cleanup).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(format!("PNPM_PROBE_CLEANUP_FAILED: {error}")),
        Err(_) => Err(
            "PNPM_PROBE_CLEANUP_TIMEOUT: pnpm version probe cleanup did not finish within 5 seconds"
                .to_string(),
        ),
    }
}

pub(super) fn monitor_probe_cleanup(
    pending: ProbeCleanupPending,
    waiter: Option<tauri::async_runtime::JoinHandle<std::io::Result<std::process::Output>>>,
    reason: String,
    terminate_tree: fn(u32) -> bool,
) -> tauri::async_runtime::JoinHandle<()> {
    super::super::super::process::mark_process_cleanup_failed(&pending.services, pending.owner, reason);
    tauri::async_runtime::spawn(async move {
        let child = pending.child.clone();
        let killer =
            tauri::async_runtime::spawn_blocking(move || terminate_probe(&child, terminate_tree));
        let wait = async move {
            if let Some(waiter) = waiter
                && let Err(error) = waiter.await
            {
                log::error!("pnpm version probe cleanup wait task failed: {error}");
            }
        };
        let (killed, ()) = tokio::join!(killer, wait);
        if !matches!(killed, Ok(Ok(()))) {
            let reason = format!(
                "PNPM_PROBE_TREE_CLEANUP_FAILED: pnpm version probe process tree termination was not confirmed: {killed:?}"
            );
            log::error!("{reason}");
            super::super::super::process::mark_process_cleanup_failed(&pending.services, pending.owner,
                reason);
            // ponytail: 未确认整树清理仅重启恢复；需自动恢复再跟踪可靠进程树身份。
            std::future::pending::<()>().await;
        }
        wait_for_probe_cleanup(&pending).await;
        if super::super::super::process::process_cleanup_failure(&pending.services, pending.owner)
            .is_some_and(|reason| reason.starts_with("PNPM_PROBE_TREE_CLEANUP_FAILED:"))
        {
            std::future::pending::<()>().await;
        }
        pending.release();
    })
}

pub(super) async fn wait_for_probe_cleanup(pending: &ProbeCleanupPending) {
    wait_for_probe_cleanup_with(
        || {
            !matches!(
                pending
                    .child
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .try_wait(),
                Ok(Some(_))
            )
        },
        PNPM_PROBE_LIVENESS_INTERVAL,
    )
    .await;
}

pub(super) async fn wait_for_probe_cleanup_with<F>(mut remains_active: F, interval: std::time::Duration)
where
    F: FnMut() -> bool,
{
    while remains_active() {
        tokio::time::sleep(interval).await;
    }
}

pub(super) fn read_probe_pipe<R: Read>(pipe: Option<R>) -> std::io::Result<Vec<u8>> {
    let mut output = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut output)?;
    }
    Ok(output)
}

pub(super) fn log_probe_fallback(pnpm: &Path, phase: &str, error: impl std::fmt::Display) {
    log::warn!(
        "pnpm version probe {phase} failed for {}: {error}; falling back to bundled pnpm",
        pnpm.display()
    );
}

/// 探测超时后进程已被强杀并回收干净时的处置：记降级日志并返回「用户 pnpm
/// 不可用」（`None`），让 [`ensure_pnpm`] 回退捆绑版 pnpm。
///
/// 版本探测只是「优先复用用户 pnpm」的优化，慢探测（corepack 首次下载确认、
/// 杀软扫描等）不该中断整次插件安装（issue #449）。只有清理未确认（进程可能
/// 仍在、锁未释放）的分支才保持 fail-closed 的 `Err`。
pub(super) fn probe_timeout_or_fallback(
    pnpm: &Path,
    reason: String,
) -> Option<std::process::Output> {
    log_probe_fallback(pnpm, "timeout", reason);
    None
}

/// 关闭 stdin 避免 Corepack 交互挂起（issue #449），注入选定 Node 避免陈旧 PATH（issue #182）。
pub(super) fn pnpm_probe_command(
    pnpm: &Path,
    args: &[&str],
    node: Option<&Path>,
    bin_dir: Option<&Path>,
) -> std::process::Command {
    let mut command = std::process::Command::new(pnpm);
    #[cfg(windows)]
    command.arg(WINDOWS_SPACE_PROBE_ARG);
    command.args(args);
    for key in super::super::super::process::PNPM_CHILD_ENV_VARS {
        command.env_remove(key);
    }
    if let Some(path) = pnpm_probe_path(pnpm, node, bin_dir) {
        command.env("PATH", path);
    }
    // 探测必须与安装走同一套解析：`build_plugin_envs` 会把候选路径写进 `DSH_PNPM`
    // 并把桌面端 shim 目录前置，`dsh plugin` 经 PATH 命中的正是那个 shim。只测
    // 候选自身会漏掉这条间接层——探测顺利拿到版本，实际安装却在两个 shim 之间
    // 反复 exec 永不返回（症状：日志停在 `dsh plugin install started` 再无下文）。
    if bin_dir.is_some() {
        command.env("DSH_PNPM", pnpm);
    }
    command.stdin(std::process::Stdio::null());
    // 打包版是 GUI 进程（无控制台）：版本探测不能弹出可见黑窗。
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

pub(super) fn parse_pnpm_major_output(pnpm: &Path, output: &std::process::Output) -> Option<u32> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        log::warn!(
            "pnpm version probe failed for {} with status {}: {}",
            pnpm.display(),
            output.status,
            stderr.trim()
        );
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout.split('.').next()?.trim().parse::<u32>().ok()
}

/// 构建 pnpm 探测专用 PATH：**与 `build_plugin_envs` 同序**——桌面端 shim 目录
/// 首位，随后选定 Node 目录、用户 pnpm 所在目录，其余环境保留。
///
/// 顺序必须一致：安装子进程的 PATH 就是 `[bin_dir, node_dir, ...]`，`dsh plugin`
/// 的 `spawnSync("pnpm")` 命中的是 `bin_dir/pnpm`，而该 shim 只会按 `DSH_PNPM`
/// 或 PATH 继续转发。探测若把 `bin_dir` 排到用户 pnpm 之后，就可能解析出与真实
/// 安装不同的 pnpm（Corepack / 转发型 shim 尤其明显），使选出的主版本与实际安装
/// 的不一致；反过来，少了 `bin_dir` 这一层就会漏掉「按 PATH 解析回桌面 shim」的
/// 间接层，得出与安装相反的结论。
pub(super) fn pnpm_probe_path(pnpm: &Path, node: Option<&Path>, bin_dir: Option<&Path>) -> Option<OsString> {
    let mut paths = Vec::new();
    if let Some(bin_dir) = bin_dir {
        paths.push(bin_dir.to_path_buf());
    }
    // 选定 Node 仍须位于 pnpm shim 目录之前：corepack 目录可能残留另一份 node，
    // bare `node` 应与桌面端预检和后续插件命令使用同一运行时。
    if let Some(parent) = node.and_then(Path::parent) {
        paths.push(parent.to_path_buf());
    }
    if let Some(parent) = pnpm.parent() {
        paths.push(parent.to_path_buf());
    }
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::join_paths(paths).ok()
}
