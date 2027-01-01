use super::*;

mod prepare;
#[cfg(unix)]
mod unix_spawn;

use prepare::{
    LaunchEnvInput, PreSpawnInput, prepare_launch_env, prepare_pre_spawn, resolve_node_abs,
};
#[cfg(unix)]
pub use unix_spawn::*;

#[cfg(windows)]
pub type HarnessChild = std::sync::Arc<std::os::windows::io::OwnedHandle>;
#[cfg(unix)]
pub type HarnessChild = std::process::Child;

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
        local_core_dir,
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
    if let Some(local_core_dir) = local_core_dir.as_deref() {
        let additions = crate::service::core::local_core_native_node_paths(local_core_dir);
        if let Some(value) = append_node_path(std::env::var_os("NODE_PATH").as_deref(), &additions)
        {
            log::info!(
                "Added local core native package directories to NODE_PATH: {}",
                additions
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            envs.insert(
                "NODE_PATH".to_string(),
                value.to_string_lossy().into_owned(),
            );
        }
    }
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
                                    ctx.emit_event(
                                        app,
                                        crate::bridge::events::HarnessProcessExited(payload),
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
