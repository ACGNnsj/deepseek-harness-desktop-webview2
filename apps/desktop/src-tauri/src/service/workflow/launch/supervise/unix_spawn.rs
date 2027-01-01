use super::super::*;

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
        .arg(crate::service::workflow::utils::HARNESS_LOG_RELAY_SCRIPT)
        .env("DSH_LOG_RELAY_PATH", log_path)
        .env(
            "DSH_LOG_RELAY_MAX_BYTES",
            crate::service::workflow::utils::DSH_MAX_LOG_BYTES.to_string(),
        )
        .env(
            "DSH_LOG_RELAY_BACKUPS",
            crate::service::workflow::utils::DSH_MAX_BACKUPS.to_string(),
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
    if crate::service::workflow::daemon::isolated_harness_enabled() {
        let stderr_log_path = crate::service::workflow::utils::detached_stderr_log_path(log_path);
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
            let control = crate::service::workflow::utils::detached_control_log_path(path);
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
        let marker = crate::service::workflow::daemon::HarnessMarker {
            pid,
            port,
            requested_port: Some(requested_port),
            launch_url: None,
        };
        if let Err(error) = crate::service::workflow::daemon::write_marker(pid_path, &marker) {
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
        let signature = crate::service::workflow::utils::spawn_detached_output_reader(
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
