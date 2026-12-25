use super::*;

#[cfg(windows)]
pub type HarnessChild = std::sync::Arc<std::os::windows::io::OwnedHandle>;
#[cfg(unix)]
pub type HarnessChild = std::process::Child;

#[cfg(unix)]
pub fn cleanup_spawned_harness_group(pid: u32, child: &mut std::process::Child) -> std::io::Result<()> {
    // 先向进程组发信号再回收组长：组长已退出但仍是僵尸时组号仍属本次启动，
    // 后代才能被一并清理；先 try_wait 回收会让组内残留后代失联。已回收的
    // 组长 PID 可能复用，组号不再补发信号——以 kill(pid, 0) 区分未回收
    // （运行中或僵尸）与已回收（ESRCH），不经过会回收僵尸的 try_wait。
    // SAFETY: 独立启动的 Harness 以 setsid 建立独立进程组；向负 PID 发送 SIGKILL
    // 只回收该新建进程组，不触碰其它进程，且不会解引用指针。
    // nosemgrep
    let leader_unreaped = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0
        || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    if leader_unreaped {
        // nosemgrep
        unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
    }
    if let Err(kill) = child.kill()
        && child.try_wait()?.is_none()
    {
        return Err(kill);
    }
    child.wait().map(|_| ())
}

#[cfg(unix)]
pub fn log_relay_pipe() -> Result<(std::os::fd::OwnedFd, std::os::fd::OwnedFd), String> {
    let (reader, writer) = std::io::pipe().map_err(|error| {
        format!("PROCESS_START_FAILED: create log relay pipe: {error}")
    })?;
    // std::io::pipe 以 O_CLOEXEC 创建，避免写端泄漏到中继自身、另一中继或 Harness。
    Ok((reader.into(), writer.into()))
}

#[cfg(unix)]
pub fn harness_process_start_time(pid: u32) -> Result<String, String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).map_err(|error| {
        format!("PROCESS_START_FAILED: read Harness process identity for {pid}: {error}")
    })?;
    let (_, tail) = stat.rsplit_once(')').ok_or_else(|| {
        format!("PROCESS_START_FAILED: malformed Harness process identity for {pid}")
    })?;
    tail.split_whitespace()
        .nth(19)
        .filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
        .map(str::to_owned)
        .ok_or_else(|| {
            format!("PROCESS_START_FAILED: malformed Harness process start time for {pid}")
        })
}

#[cfg(unix)]
pub fn spawn_log_relay(
    node: &Path,
    log_path: &Path,
    expected_port: Option<u16>,
    read_fd: std::os::fd::OwnedFd,
    owner_pid: u32,
    owner_start: &str,
    appimage_library_path: Option<&std::ffi::OsStr>,
) -> Result<(), String> {
    use std::os::unix::process::CommandExt;

    let mut relay = Command::new(node);
    if let Some(path) = appimage_library_path {
        relay.env("LD_LIBRARY_PATH", path);
    }
    relay
        .arg("-e")
        .arg(super::super::utils::HARNESS_LOG_RELAY_SCRIPT)
        .env("DSH_LOG_RELAY_PATH", log_path)
        .env(
            "DSH_LOG_RELAY_MAX_BYTES",
            super::super::utils::DSH_MAX_LOG_BYTES.to_string(),
        )
        .env(
            "DSH_LOG_RELAY_BACKUPS",
            super::super::utils::DSH_MAX_BACKUPS.to_string(),
        )
        .env("DSH_LOG_RELAY_HARNESS_PID", owner_pid.to_string())
        .env("DSH_LOG_RELAY_HARNESS_START", owner_start)
        .env("ELECTRON_RUN_AS_NODE", "1")
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH")
        .stdin(Stdio::from(read_fd))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(port) = expected_port {
        relay.env("DSH_LOG_RELAY_PORT", port.to_string());
    }
    // SAFETY: pre-exec 钩子只调用异步信号安全的 libc::setsid，随后 exec；
    // 错误通过 std::io::Error 返回，不执行非异步信号安全操作。
    // nosemgrep
    unsafe {
        relay.pre_exec(|| {
            if libc::setsid() == -1 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let mut child = relay.spawn().map_err(|error| {
        format!(
            "PROCESS_START_FAILED: spawn log relay for {}: {error}",
            log_path.display()
        )
    })?;
    let _ = std::thread::Builder::new()
        .name("harness-log-relay".into())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}


#[cfg(unix)]
#[expect(
    clippy::too_many_arguments,
    reason = "Unix harness spawn needs the command inputs, log targets, and requested port"
)]
pub fn spawn_unix_harness(
    ctx: &ProfileCtx,
    workflow: &WorkflowServices,
    node_abs: &Path,
    args: Vec<OsString>,
    envs: &HashMap<String, String>,
    core_dir: &Path,
    removed_env: &[&str],
    appimage_library_path: Option<&std::ffi::OsStr>,
    log_path: &Path,
    pid_path: &Path,
    port: u16,
    requested_port: u16,
) -> Result<
    (
        OwnedProcess,
        HarnessChild,
        std::io::Result<std::sync::mpsc::Receiver<bool>>,
    ),
    String,
> {
    use std::os::unix::process::CommandExt;
    #[cfg(not(target_os = "linux"))]
    let _ = appimage_library_path;
    let mut command = Command::new(node_abs);
    command
        .args(args)
        .envs(envs)
        .current_dir(core_dir)
        .stdin(Stdio::null());
    #[cfg(target_os = "linux")]
    if let Some(path) = appimage_library_path.as_deref() {
        command.env("LD_LIBRARY_PATH", path);
    }
    for name in removed_env {
        command.env_remove(name);
    }
    if super::super::daemon::isolated_harness_enabled() {
        let stderr_log_path = super::super::utils::detached_stderr_log_path(log_path);
        for path in [log_path, stderr_log_path.as_path()] {
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .map_err(|error| {
                    format!(
                        "PROCESS_START_FAILED: open Harness log {}: {error}",
                        path.display()
                    )
                })?;
            let control = super::super::utils::detached_control_log_path(path);
            match fs::remove_file(&control) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(format!(
                        "PROCESS_START_FAILED: reset Harness log control {}: {error}",
                        control.display()
                    ));
                }
            }
        }
        let start_offset = fs::metadata(log_path).map_or(0, |meta| meta.len());
        let stderr_start_offset = fs::metadata(&stderr_log_path).map_or(0, |meta| meta.len());
        let (stdout_reader, stdout_writer) = log_relay_pipe()?;
        let (stderr_reader, stderr_writer) = log_relay_pipe()?;
        command
            .stdout(Stdio::from(stdout_writer))
            .stderr(Stdio::from(stderr_writer));
        // SAFETY: pre-exec 钩子只调用异步信号安全的 libc::setsid，随后
        // exec；错误通过 std::io::Error 返回，不执行非异步信号安全操作。
        // nosemgrep
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        let mut child = command
            .spawn()
            .map_err(|error| format!("PROCESS_START_FAILED: {error}"))?;
        let pid = child.id();
        let owner_start = match harness_process_start_time(pid) {
            Ok(start) => start,
            Err(error) => {
                let _ = cleanup_spawned_harness_group(pid, &mut child);
                return Err(error);
            }
        };
        for (relay_log, relay_port, reader) in [
            (log_path, Some(port), stdout_reader),
            (stderr_log_path.as_path(), None, stderr_reader),
        ] {
            if let Err(error) = spawn_log_relay(
                node_abs,
                relay_log,
                relay_port,
                reader,
                pid,
                &owner_start,
                appimage_library_path.as_deref(),
            ) {
                let _ = cleanup_spawned_harness_group(pid, &mut child);
                return Err(error);
            }
        }
        let marker = super::super::daemon::HarnessMarker {
            pid,
            port,
            requested_port: Some(requested_port),
            launch_url: None,
        };
        if let Err(error) = super::super::daemon::write_marker(pid_path, &marker) {
            let cleanup = cleanup_spawned_harness_group(pid, &mut child);
            return Err(match cleanup {
                Ok(()) => format!(
                    "HARNESS_MARKER_WRITE_FAILED: {}: {error}",
                    pid_path.display()
                ),
                Err(cleanup) => format!(
                    "HARNESS_MARKER_WRITE_FAILED: {}: {error}; HARNESS_CLEANUP_FAILED: process {pid}: {cleanup}",
                    pid_path.display()
                ),
            });
        }
        let signature = super::super::utils::spawn_detached_output_reader(
            ctx,
            workflow,
            log_path.to_path_buf(),
            start_offset,
            stderr_log_path,
            stderr_start_offset,
            pid,
            port,
            pid_path.to_path_buf(),
            Some(owner_start.clone()),
        );
        Ok((
            OwnedProcess {
                pid,
                #[cfg(target_os = "linux")]
                start_time: Some(owner_start),
            },
            child,
            signature,
        ))
    } else {
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let mut child = command
            .spawn()
            .map_err(|error| format!("PROCESS_START_FAILED: {error}"))?;
        let pid = child.id();
        let signature = spawn_output_readers(
            ctx,
            workflow,
            child.stdout.take(),
            child.stderr.take(),
            log_path.to_path_buf(),
        );
        Ok((
            OwnedProcess {
                pid,
                #[cfg(target_os = "linux")]
                start_time: None,
            },
            child,
            signature,
        ))
    }
}


pub fn fatal_report_path(log_path: &Path) -> PathBuf {
    static NEXT_REPORT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = NEXT_REPORT.fetch_add(1, Ordering::Relaxed);
    log_path.with_file_name(format!(
        "harness-fatal-{}-{timestamp}-{sequence}.json",
        std::process::id()
    ))
}

pub fn log_fatal_report(log_path: &PathBuf, report_path: &Path, services: &WorkflowServices) {
    if report_path.is_file() {
        let line = format!("ERROR HARNESS_FATAL_REPORT: {}", report_path.display());
        append_log(services, log_path, &line);
        log::error!("{line}");
    }
}

pub fn wait_harness(
    child: &mut HarnessChild,
    timeout: Option<std::time::Duration>,
) -> Result<Option<Option<i64>>, String> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, INFINITE, WaitForSingleObject,
        };

        let handle = child.as_raw_handle();
        let millis = timeout.map_or(INFINITE, |value| value.as_millis() as u32);
        // nosemgrep
        match unsafe { WaitForSingleObject(handle, millis) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                // nosemgrep
                let mut code = 0;
                Ok(Some(
                    // nosemgrep
                    (unsafe { GetExitCodeProcess(handle, &mut code) } != 0)
                        .then_some(i64::from(code)),
                ))
            // nosemgrep
            }
            _ => Err(format!(
                "PROCESS_WAIT_FAILED: {}",
                std::io::Error::last_os_error()
            )),
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;

        // issue #1490：Unix 被信号终止时 ExitStatus::code() 为空，改用负信号号上报，
        // 让退出日志写出 "terminated by SIGSEGV"；退出载荷仍是空退出码。
        fn exit_code(exit: std::process::ExitStatus) -> Option<i64> {
            exit.code()
                .map(i64::from)
                .or_else(|| exit.signal().map(signal_exit_code))
        }

        let Some(timeout) = timeout else {
            return child
                .wait()
                .map(|exit| Some(exit_code(exit)))
                .map_err(|error| format!("PROCESS_WAIT_FAILED: {error}"));
        };
        let deadline = std::time::Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(exit)) => return Ok(Some(exit_code(exit))),
                Ok(None) if std::time::Instant::now() >= deadline => return Ok(None),
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
                Err(error) => return Err(format!("PROCESS_WAIT_FAILED: {error}")),
            }
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "supervision needs the exit sink, log target, readiness sender, guards, and four injected steps"
)]
// nosemgrep
pub struct SuperviseHooks<'a> {
    pub guards: (LaunchGuard, tokio::sync::OwnedMutexGuard<()>),
    pub spawn: Box<
        dyn FnMut(
                &Path,
            ) -> Result<
                (
                    OwnedProcess,
                    HarnessChild,
                    std::io::Result<std::sync::mpsc::Receiver<bool>>,
                ),
                String,
            > + 'a,
    >,
    pub reset: Box<dyn FnMut() + 'a>,
    pub persist: Box<dyn FnMut(u32) + 'a>,
    pub probe: Box<
        dyn FnMut(&mut HarnessChild, Option<std::time::Duration>)
            -> Result<Option<Option<i64>>, String> + 'a,
    >,
}

pub fn supervise_harness(
    ctx: &ProfileCtx,
    workflow: &WorkflowServices,
    mut on_exit: impl FnMut(u32, Option<i64>, Option<&Path>),
    log_path: &PathBuf,
    started: &mut Option<tokio::sync::oneshot::Sender<Result<(), String>>>,
    hooks: SuperviseHooks<'_>,
) -> Result<(), String> {
    let SuperviseHooks { guards, mut spawn, mut reset, mut persist, mut probe } = hooks;
    let mut guards = Some(guards);
    let mut previous_exit = None;
    for attempt in 1..=3 {
        let report_path = fatal_report_path(log_path);
        let registered = register_owned_process(ctx, previous_exit.map(|(pid, _)| pid), || {
            if previous_exit.is_some() {
                reset();
            }
            let (owned, child, signature) = spawn(&report_path)?;
            #[cfg(unix)]
            let mut child = child;
            let pid = owned.pid;
            let signature = match signature {
                Ok(signature) => {
                    persist(pid);
                    Ok(signature)
                }
                Err(error) => {
                    let error = format!("PROCESS_START_FAILED: spawn output reader: {error}");
                    #[cfg(windows)]
                    let cleanup = {
                        use std::os::windows::io::AsRawHandle;
                        super::super::process::terminate_windows_process(
                            pid,
                            child.as_raw_handle(),
                            super::super::process::kill_pid_tree,
                        )
                    };
                    #[cfg(unix)]
                    let cleanup = {
                        // 线程耗尽时不依赖再创建外部 kill 进程；未 reap 的 PID 不会复用。
                        cleanup_spawned_harness_group(pid, &mut child)
                    }
                    .map_err(|cleanup: std::io::Error| {
                        format!("HARNESS_CLEANUP_FAILED: process {pid}: {cleanup}")
                    });
                    match cleanup {
                        Ok(()) => return Err(error),
                        Err(cleanup) => Err(format!("{error}; {cleanup}")),
                    }
                }
            };
            Ok((owned, (pid, child, signature)))
        });
        let (pid, mut child, signature) = match registered {
            Ok(Some(process)) => process,
            Ok(None) => return Err("STARTUP_CANCELLED: Harness launch was stopped".into()),
            Err(error) => {
                if let Some((pid, code)) = previous_exit {
                    on_exit(pid, code, None);
                }
                return Err(error);
            }
        };
        let signature = signature?;
        log::info!("Harness process spawned and registered: pid={pid}, attempt={attempt}");
        if let Some(started) = started.take() {
            let _ = started.send(Ok(()));
        }
        let mut wait = |timeout| {
            let result = probe(&mut child, timeout);
            if let Err(error) = &result {
                log::error!(
                    "{error}; terminating this Harness process before releasing its monitor"
                );
                #[cfg(windows)]
                {
                    use std::os::windows::io::AsRawHandle;
                    super::super::process::terminate_windows_process(
                        pid,
                        child.as_raw_handle(),
                        super::super::process::kill_pid_tree,
                    )?;
                }
                #[cfg(unix)]
                {
                    super::super::process::kill_pid_tree(pid);
                    child
                        .wait()
                        .map_err(|cleanup| format!("{error}; cleanup failed: {cleanup}"))?;
                }
                on_exit(pid, None, Some(&report_path));
            }
            result
        };
        let code = match wait(Some(std::time::Duration::from_millis(2500)))? {
            Some(code) => code,
            None => {
                let (launch, transition) = guards.take().unwrap();
                drop(launch);
                drop(transition);
                let code = wait(None)?.flatten();
                on_exit(pid, code, Some(&report_path));
                return Ok(());
            }
        };
        // 子孙进程可能继承 stderr 写端；只等本轮签名，不能等无界 EOF。
        let duplicate = matches!(
            signature.recv_timeout(std::time::Duration::from_millis(250)),
            Ok(true)
        );
        if code == Some(1) && duplicate && attempt < 3 {
            log_fatal_report(log_path, &report_path, workflow);
            log::warn!(
                "DUPLICATE_LOADER_ENTRY: dsh exited early with duplicate loader entry \
                 (pid={pid}, code=1); resetting profile root and relaunching (attempt {attempt}/3)"
            );
            previous_exit = Some((pid, code));
            continue;
        }
        on_exit(pid, code, Some(&report_path));
        return Ok(());
    }
    unreachable!()
}

// nosemgrep
struct LaunchEnvInput<'a> {
    setting: &'a config::Setting,
    dsh_home: &'a Path,
    node_abs: &'a Path,
    plugin: &'a PluginServices,
    bin_dir: PathBuf,
    git_dir: Option<PathBuf>,
    user_pnpm: Option<PathBuf>,
    active_profile: &'a str,
    profile_root: &'a Path,
    pnpm_root: PathBuf,
    pnpm_binary: PathBuf,
    core_version: Option<String>,
    notifications: &'a Arc<OnceLock<crate::AppHandle>>,
}

// 先规范化为绝对路径并用 dunce::canonicalize（std::fs::canonicalize 在 Windows 上
// 返回 `\\?\` verbatim 前缀，cmd.exe 无法启动这种路径，导致 pnpm/dsh shim 报错）。
fn resolve_node_abs(notifications: &Arc<OnceLock<crate::AppHandle>>) -> Result<PathBuf, String> {
    let app_handle = notifications
        .get()
        .ok_or("APP_HANDLE_UNAVAILABLE: launch handle was not set")?;
    dunce::canonicalize(super::super::node_executable(app_handle)?)
        .map_err(|error| format!("ELECTRON_EXECUTABLE_INVALID: {error}"))
}


async fn prepare_launch_env(input: LaunchEnvInput<'_>, envs: &mut HashMap<String, String>) -> Result<(), String> {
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


struct PreSpawnInput<'a> {
    active_profile: &'a str,
    base: &'a Path,
    profile_root: &'a Path,
    dsh_home: &'a Path,
    dsh_binary_path: &'a Path,
    caches: &'a RuntimeCaches,
    plugin: &'a PluginServices,
    workflow: &'a WorkflowServices,
    node_abs: &'a Path,
    setting: &'a config::Setting,
    resources: &'a Option<PathBuf>,
    pid_path: &'a Path,
}

async fn prepare_pre_spawn(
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


pub async fn launch_prepared(
    plan: LaunchPlan,
    guards: (LaunchGuard, tokio::sync::OwnedMutexGuard<()>),
    notifications: Arc<OnceLock<crate::AppHandle>>,
    caches: &RuntimeCaches,
    // nosemgrep
    workflow: &WorkflowServices,
    plugin: &PluginServices,
    #[cfg(windows)] job: Option<Arc<super::super::win_spawn::ProcessJob>>,
) -> Result<(), String> {
    let prepared_started = std::time::Instant::now();
    let mut phase_started = prepared_started;
    let mark_phase = |name: &str, phase_started: &mut std::time::Instant| {
        let now = std::time::Instant::now();
        log::info!(
            "STARTUP_PHASE: name={name} ms={} prepared_total={}",
            now.duration_since(*phase_started).as_millis(),
            now.duration_since(prepared_started).as_millis()
        );
        *phase_started = now;
    };
    let LaunchPlan {
        setting,
        ctx,
        dsh_binary: dsh_binary_path,
        core_dir,
        profile_root,
        dsh_home,
        base,
        bin_dir,
        pnpm_root,
        pnpm_binary,
        pid_path,
        resources,
        git_dir,
        user_pnpm,
        core_version,
        requested_port,
    } = plan;
    let active_profile = ctx.profile().to_owned();
    let native_bridge = if needs_native_bridge(&dsh_binary_path) {
        Some(crate::service::core::prepare_native_bridge(&bin_dir)?)
    } else {
        None
    };
    let node_abs = resolve_node_abs(&notifications)?;

    let mut envs: HashMap<String, String> = HashMap::new();
    prepare_launch_env(
        LaunchEnvInput {
            setting: &setting,
            dsh_home: &dsh_home,
            node_abs: &node_abs,
            plugin,
            bin_dir,
            git_dir,
            user_pnpm,
            active_profile: &active_profile,
            profile_root: &profile_root,
            pnpm_root,
            pnpm_binary,
            core_version,
            notifications: &notifications,
        },
        &mut envs,
    )
    .await?;
    let (_appimage_library_path, removed_env) = configure_appimage_environment(&mut envs);

    let (log_path, hmr_patch, port, heap_mb) = prepare_pre_spawn(
        PreSpawnInput {
            active_profile: &active_profile,
            base: &base,
            profile_root: &profile_root,
            dsh_home: &dsh_home,
            dsh_binary_path: &dsh_binary_path,
            caches,
            plugin,
            workflow,
            node_abs: &node_abs,
            setting: &setting,
            resources: &resources,
            pid_path: &pid_path,
        },
        &mut envs,
    )
    .await?;
    mark_phase("patch_entry_preflight", &mut phase_started);
    mark_phase("pre_spawn_setup", &mut phase_started);
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let node_version_cache = caches.node_version_cache.clone();
    let workflow = workflow.clone();
    std::thread::Builder::new()
        .name("harness-startup".into())
        .spawn(move || {
            {
                let mut started = Some(started_tx);
                let exit_pid_path = pid_path.clone();
                let result = supervise_harness(
        &ctx,
        &workflow,
        |pid, code, report_path| {
                        let released = on_owned_process_exit_at(
                            &ctx,
                            pid,
                            |_| {
                                if let Some(report_path) = report_path {
                                    log_fatal_report(&log_path, report_path, &workflow);
                                }
                                code
                            },
                            |payload| {
                                if let Some(app) = notifications.get() {
                                    status::emit_status(&ctx, app);
                                    ctx.emit(
                                        app,
                                        HARNESS_PROCESS_EXITED_EVENT,
                                        payload,
                                    );
                                }
                            },
                        );
                        remove_marker_after_release(&exit_pid_path, pid, released.is_some());
                    },
        &log_path,
        &mut started,
        SuperviseHooks {
            guards: guards,
            spawn: Box::new(|report_path| {
                        let use_system_ca = should_use_system_ca(
                            &node_abs,
                            config::get_node_version_of_path(
                                &node_version_cache,
                                &node_abs,
                            )
                            .as_deref(),
                        );
                        let mut args = build_harness_args(
                            &dsh_binary_path,
                            &active_profile,
                            hmr_patch.as_deref(),
                            port,
                            heap_mb,
                            report_path,
                            use_system_ca,
                        );
                        if let Some(bridge) = &native_bridge {
                            args.splice(
                                0..0,
                                [
                                    OsString::from("--require"),
                                    bridge.as_os_str().to_os_string(),
                                ],
                            );
                        }
                        #[cfg(windows)]
                        {
                            use std::os::windows::io::{FromRawHandle, OwnedHandle};
                            let spawned = if let Some(job) = job.as_deref() {
                                super::super::win_spawn::spawn_with_hidden_console_in_job(
                                    &node_abs,
                                    &args,
                                    Some(&core_dir),
                                    &envs,
                                    job,
                                    &removed_env,
                                )
                            } else {
                                super::super::win_spawn::spawn_with_hidden_console_owned(
                                    &node_abs,
                                    &args,
                                    Some(&core_dir),
                                    &envs,
                                    &removed_env,
                                )
                            };
                            let (stdout, stderr, pid, handle) = spawned
                                .map_err(|error| format!("PROCESS_START_FAILED: {error}"))?;
                            // nosemgrep
                            let handle = Arc::new(unsafe { OwnedHandle::from_raw_handle(handle) });
                            let signature =
                                spawn_output_readers(
                                    &ctx,
                                    &workflow,
                                    // nosemgrep
                                    Some(stdout),
                                    Some(stderr),
                                    log_path.clone(),
                                );
                            Ok((
                                OwnedProcess {
                                    pid,
                                    handle: handle.clone(),
                                },
                                handle,
                                signature,
                            ))
                        }
                        #[cfg(unix)]
                        {
                            spawn_unix_harness(
                                &ctx,
                                &workflow,
                                &node_abs,
                                args,
                                &envs,
                                &core_dir,
                                &removed_env,
                                _appimage_library_path.as_deref(),
                                &log_path,
                                &pid_path,
                                port,
                                requested_port,
                            )
                        }
                    }),
            reset: Box::new(|| reset_active_profile_root(&profile_root)),
            persist: Box::new(|pid| {
                        super::super::daemon::persist_marker(&pid_path, pid, port, requested_port);
                    }),
            probe: Box::new(wait_harness),
        },
    );
                if let Err(error) = result {
                    log::error!("Harness startup supervisor failed: {error}");
                    if let Some(started) = started.take() {
                        let _ = started.send(Err(error));
                    }
                }
            }
        })
        .map_err(|error| format!("PROCESS_START_FAILED: spawn startup supervisor: {error}"))?;
    let result = started_rx
        .await
        .map_err(|error| format!("PROCESS_START_FAILED: startup supervisor ended: {error}"))?;
    mark_phase("spawn_and_register", &mut phase_started);
    result
}
