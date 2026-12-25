use super::*;

#[test]
fn occupied_port_advances_to_a_free_port() {
    let mut checked = Vec::new();
    let selected = find_available_port_by(3080, |port| {
        checked.push(port);
        Ok(port < 3082)
    })
    .expect("find next free port");

    assert_eq!(selected, 3082);
    assert_eq!(checked, vec![3080, 3081, 3082]);
}

#[test]
fn occupied_port_reports_exhaustion_at_max_port() {
    let error = find_available_port_by(u16::MAX, |_| Ok(true)).expect_err("port exhaustion");
    assert!(error.starts_with("PORT_EXHAUSTED:"));
}

#[test]
fn confirmed_orphan_cleanup_failure_does_not_advance_port() {
    let mut checked = Vec::new();
    let error = find_available_port_by(3080, |port| {
        checked.push(port);
        Err("HARNESS_CLEANUP_FAILED: retained listener".to_string())
    })
    .unwrap_err();
    assert_eq!(error, "HARNESS_CLEANUP_FAILED: retained listener");
    assert_eq!(checked, vec![3080]);
}

#[test]
fn directory_core_receives_the_native_bridge_on_linux() {
    let binary = Path::new("/opt/dsh/node_modules/@deepseek-ai/dsh/lib/bin.js");
    assert_eq!(needs_native_bridge(binary), cfg!(target_os = "linux"));
}

#[test]
fn archived_core_always_receives_the_native_bridge() {
    let binary = Path::new("/opt/core/core-linux-x64.asar/node_modules/@deepseek-ai/dsh/lib/bin.js");
    assert!(needs_native_bridge(binary));
}

fn text_args(args: &[OsString]) -> Vec<String> {
    args.iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

/// `--patch` 必须排在子命令参数之前：`dsh` 的选项收集器在遇到第一个非选项
/// 参数（内层应用名）之后会把剩余参数整段透传，排在其后的 `--patch` 会被内层
/// 应用判为未知选项并立刻退出（实测）。
#[test]
fn patch_layer_argument_precedes_the_port_flags() {
    let patch = Path::new("D:/app-data/cordis.hmr.patch.yml");
    let args = build_harness_args(
        Path::new("D:/core/lib/bin.js"),
        "tauri",
        Some(patch),
        3080,
        None,
        Path::new("D:/app-data/logs/fatal.json"),
        false,
    );
    assert_eq!(
        text_args(&args),
        vec![
            "--report-on-fatalerror".to_string(),
            "--report-directory=D:/app-data/logs".to_string(),
            "--report-filename=fatal.json".to_string(),
            "D:/core/lib/bin.js".to_string(),
            "--profile".to_string(),
            "tauri".to_string(),
            "--patch".to_string(),
            "D:/app-data/cordis.hmr.patch.yml".to_string(),
            "--port".to_string(),
            "3080".to_string(),
            "--no-open".to_string(),
        ]
    );
}

#[test]
fn desktop_carrier_keeps_original_entry_and_host_arguments() {
    let bin = Path::new("D:/core/lib/bin.js");
    let args = build_harness_args(
        bin,
        "desktop",
        Some(Path::new("D:/patch.yml")),
        3080,
        Some(4096),
        Path::new("D:/fatal.json"),
        false,
    );
    let text = text_args(&args);
    assert_eq!(text[0], "--max-old-space-size=4096");
    assert_eq!(
        &args[4..6],
        &crate::service::profile::carrier_node_args(true)
    );
    assert_eq!(
        &text[6..],
        [
            "D:/core/lib/bin.js",
            "--profile",
            "desktop",
            "--patch",
            "D:/patch.yml",
            "--port",
            "3080",
            "--no-open"
        ]
    );
}

#[test]
fn fatal_report_flags_precede_the_script_path() {
    let args = build_harness_args(
        Path::new("D:/core/lib/bin.js"),
        "tauri",
        None,
        3081,
        None,
        Path::new("D:/用户 data/logs/fatal.json"),
        false,
    );
    let text = text_args(&args);
    assert_eq!(text[0], "--report-on-fatalerror");
    assert_eq!(text[1], "--report-directory=D:/用户 data/logs");
    assert_eq!(text[2], "--report-filename=fatal.json");
    assert_eq!(text[3], "D:/core/lib/bin.js");
}

#[test]
fn fatal_report_paths_are_distinct_for_each_spawn_attempt() {
    let log = Path::new("D:/用户 data/logs/dsh-web.log");
    let first = fatal_report_path(log);
    let second = fatal_report_path(log);
    assert_eq!(first.parent(), Some(Path::new("D:/用户 data/logs")));
    assert_eq!(first.extension(), Some(std::ffi::OsStr::new("json")));
    assert_ne!(first, second);
}

#[test]
fn fatal_report_log_only_names_this_attempts_existing_file_without_reading_it() {
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("dsh-web.log");
    fs::write(&log, "existing error\n").unwrap();
    let stale = fatal_report_path(&log);
    fs::write(&stale, b"secret environment").unwrap();
    let report = fatal_report_path(&log);
    log_fatal_report(&log, &report, &WorkflowServices::default());
    assert_eq!(fs::read_to_string(&log).unwrap(), "existing error\n");
    fs::create_dir(&report).unwrap();
    log_fatal_report(&log, &report, &WorkflowServices::default());
    assert_eq!(fs::read_to_string(&log).unwrap(), "existing error\n");
    fs::remove_dir(&report).unwrap();
    fs::write(&report, b"\xffsecret environment").unwrap();
    log_fatal_report(&log, &report, &WorkflowServices::default());
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        format!(
            "existing error\nERROR HARNESS_FATAL_REPORT: {}\n",
            report.display()
        )
    );
}

#[test]
fn heap_option_stays_ahead_of_the_script_path() {
    let args = build_harness_args(
        Path::new("D:/core/lib/bin.js"),
        "tauri",
        None,
        3081,
        Some(4096),
        Path::new("D:/logs/fatal.json"),
        false,
    );
    let text = text_args(&args);
    assert_eq!(text[0], "--max-old-space-size=4096");
    assert_eq!(text[1], "--report-on-fatalerror");
    assert_eq!(text[4], "D:/core/lib/bin.js");
    assert!(!text.contains(&"--patch".to_string()));
}

/// issue #1530：`--use-system-ca` 是 Node 的进程级选项，必须落在脚本路径之前；
/// 落到脚本之后会被当成 dsh 的业务参数。桌面载体（--input-type/--eval）同理。
#[test]
fn system_ca_flag_precedes_the_script_path() {
    let bin = Path::new("D:/core/lib/bin.js");
    let plain = text_args(&build_harness_args(
        bin,
        "tauri",
        None,
        3080,
        None,
        Path::new("D:/logs/fatal.json"),
        true,
    ));
    assert_eq!(plain[3], "--use-system-ca");
    assert_eq!(plain[4], "D:/core/lib/bin.js");

    let carrier = text_args(&build_harness_args(
        bin,
        "desktop",
        None,
        3080,
        None,
        Path::new("D:/logs/fatal.json"),
        true,
    ));
    assert_eq!(carrier[5], "--use-system-ca");
    assert_eq!(carrier[6], "D:/core/lib/bin.js");
}

/// 幂等：环境已给过该 flag 时不再追加，但参数布局（脚本之前）不变。
#[test]
fn system_ca_flag_is_not_duplicated_when_already_inherited() {
    assert!(node_options_has_system_ca_flag("--use-system-ca"));
    assert!(node_options_has_system_ca_flag(
        "--trace-warnings --use-system-ca --max-old-space-size=4096"
    ));
    assert!(node_options_has_system_ca_flag("'--use-system-ca'"));
    assert!(!node_options_has_system_ca_flag("--trace-warnings"));
    assert!(!node_options_has_system_ca_flag("--use-system-ca-enabled"));
    assert!(!node_options_has_system_ca_flag(""));
}

/// Node < 22.15 不认识该 flag，注入会让核心直接退出，必须降级为不注入。
///
/// 这里只防“炸”，不保证“给了开关就有效果”：门槛只看运行时认不认这个开关
/// （Node 23.8 认得，但只有 Windows 与 macOS 接上了实现）。
#[test]
fn system_ca_flag_only_applies_to_supported_runtimes() {
    assert!(system_ca_supported(Some("24.21.0")));
    assert!(system_ca_supported(Some("22.15.0")));
    assert!(system_ca_supported(Some("v22.15.0")));
    assert!(!system_ca_supported(Some("22.14.9")));
    assert!(!system_ca_supported(Some("20.11.1")));
    assert!(!system_ca_supported(None));
    assert!(!system_ca_supported(Some("not-a-version")));
    // 23.5–23.7 根本没有这个开关：注入会让核心直接退出。
    assert!(!system_ca_supported(Some("23.5.0")));
    assert!(!system_ca_supported(Some("23.7.0")));
}

struct SupervisedNode {
    root: tempfile::TempDir,
    instance: std::sync::Arc<super::super::instances::Instance>,
    started: Option<tokio::sync::oneshot::Receiver<Result<(), String>>>,
    finished: std::sync::mpsc::Receiver<Result<(), String>>,
    worker: Option<std::thread::JoinHandle<()>>,
    attempts: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    spawned: std::sync::Arc<std::sync::Mutex<Option<OwnedProcess>>>,
    resets: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    transition: std::sync::Arc<tokio::sync::Mutex<()>>,
    probe_entered: std::sync::mpsc::Receiver<()>,
    probe_release: Option<std::sync::mpsc::Sender<()>>,
}

impl SupervisedNode {
    fn new(script: &str) -> Self {
        Self::with_probe(script, 0, false)
    }

    fn with_probe(script: &str, reader: usize, early_exit: bool) -> Self {
        use std::sync::{Arc, Mutex, atomic::AtomicUsize};

        let node = crate::service::workflow::test_runtime_executable()
            .expect("bundled Electron runtime required for supervisor tests");
        let root = tempfile::tempdir().unwrap();
        let path = root.path().to_path_buf();
        let script_path = path.join("fixture.cjs");
        fs::write(&script_path, script).unwrap();
        fs::create_dir_all(path.join("AppData/Local")).unwrap();
        fs::create_dir_all(path.join("AppData/Roaming")).unwrap();
        let envs: HashMap<String, String> = HashMap::from([
            ("HOME".into(), path.to_string_lossy().into_owned()),
            ("USERPROFILE".into(), path.to_string_lossy().into_owned()),
            (
                "APPDATA".into(),
                path.join("AppData/Roaming").to_string_lossy().into_owned(),
            ),
            (
                "LOCALAPPDATA".into(),
                path.join("AppData/Local").to_string_lossy().into_owned(),
            ),
            ("DSH_E2E_HOME".into(), path.to_string_lossy().into_owned()),
            ("ELECTRON_RUN_AS_NODE".into(), "1".into()),
            ("NODE_OPTIONS".into(), String::new()),
            ("NODE_PATH".into(), String::new()),
        ]);
        let profile = format!("supervisor-{}", path.file_name().unwrap().to_string_lossy());
        let instance = super::super::instances::instance_of(&profile);
        instance.launching.store(true, Ordering::SeqCst);
        *instance.status.lock().unwrap() = status::Status::Starting;
        let attempts = Arc::new(AtomicUsize::new(0));
        let resets = Arc::new(AtomicUsize::new(0));
        let transition = Arc::new(tokio::sync::Mutex::new(()));
        let guards = (
            LaunchGuard(instance.launching.clone()),
            transition.clone().try_lock_owned().unwrap(),
        );
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (finished_tx, finished) = std::sync::mpsc::channel();
        let (probe_entered_tx, probe_entered) = std::sync::mpsc::channel();
        let (probe_release, probe_release_rx) = std::sync::mpsc::channel();
        let spawned = Arc::new(Mutex::new(None));
        let spawned_process = spawned.clone();
        let spawn_count = attempts.clone();
        let reset_count = resets.clone();
        let worker = std::thread::spawn(move || {
            let log = path.join("dsh-web.log");
            let mut started = Some(started_tx);
            let mut probe_entered_tx = Some(probe_entered_tx);
            let result = super::super::utils::with_output_reader_failure(reader, || {
                let supervise_ctx =
                    super::super::instances::ProfileCtx::for_profile(profile.clone());
                supervise_harness(
                    &supervise_ctx,
                    &WorkflowServices::default(),
                    
                    |pid, code, report_path| {
                        on_owned_process_exit_at(&supervise_ctx, 
                            pid,
                            |_| {
                                if let Some(report_path) = report_path {
                                    log_fatal_report(&log, report_path,
                                        &WorkflowServices::default());
                                }
                                code
                            },
                            |_| {},
                        );
                    },
                    &log,
                    &mut started,
                    guards,
                    |_| {
                        if spawn_count.fetch_add(1, Ordering::SeqCst) > 0
                            && !fs::read_to_string(path.join("cordis.yml"))
                                .unwrap()
                                .ends_with("\n[]\n")
                        {
                            return Err("FIXTURE_PROFILE_NOT_RESET: stale root".into());
                        }
                        if path.join("fail-next-spawn").exists() {
                            return Err(
                                "PROCESS_START_FAILED: fixture retry spawn failure".into(),
                            );
                        }
                        fs::write(path.join("cordis.yml"), "- stale-loader-entry\n")
                            .unwrap();
                        #[cfg(windows)]
                        {
                            use std::os::windows::io::{FromRawHandle, OwnedHandle};
                            let (stdout, stderr, pid, handle) =
                                super::super::win_spawn::spawn_with_hidden_console_owned(
                                    &node,
                                    &[script_path.clone().into_os_string()],
                                    Some(&path),
                                    &envs,
                                    &[],
                                )
                                .map_err(
                                    |error| format!("PROCESS_START_FAILED: {error}"),
                                )?;
                            let handle =
                                // nosemgrep
                                Arc::new(unsafe { OwnedHandle::from_raw_handle(handle) });
                            let owned = OwnedProcess {
                                pid,
                                handle: handle.clone(),
                            };
                            *spawned_process.lock().unwrap() = Some(owned.clone());
                            let signature = spawn_output_readers(
                                &supervise_ctx,
                                &WorkflowServices::default(),
                                Some(stdout),
                                Some(stderr),
                                log.clone(),
                            );
                            Ok((owned, handle, signature))
                        }
                        #[cfg(unix)]
                        {
                            use std::os::unix::process::CommandExt;
                            let mut child = Command::new(&node)
                                .arg(&script_path)
                                .envs(&envs)
                                .current_dir(&path)
                                .stdin(Stdio::null())
                                .stdout(Stdio::piped())
                                .stderr(Stdio::piped())
                                .process_group(0)
                                .spawn()
                                .map_err(|error| {
                                    format!("PROCESS_START_FAILED: {error}")
                                })?;
                            let pid = child.id();
                            let owned = OwnedProcess {
                                pid,
                                #[cfg(target_os = "linux")]
                                start_time: None,
                            };
                            *spawned_process.lock().unwrap() = Some(owned.clone());
                            let signature = spawn_output_readers(
                                &supervise_ctx,
                                &WorkflowServices::default(),
                                child.stdout.take(),
                                child.stderr.take(),
                                log.clone(),
                            );
                            Ok((owned, child, signature))
                        }
                    },
                    || {
                        reset_count.fetch_add(1, Ordering::SeqCst);
                        reset_active_profile_root(&path);
                    },
                    |pid| fs::write(path.join("harness.pid"), pid.to_string()).unwrap(),
                    |child, timeout| {
                        if let Some(entered) = probe_entered_tx.take() {
                            entered.send(()).unwrap();
                            probe_release_rx.recv().map_err(|error| {
                                format!("FIXTURE_PROBE_RELEASE_FAILED: {error}")
                            })?;
                        }
                        if early_exit {
                            let exited = wait_harness(
                                child,
                                Some(std::time::Duration::from_secs(20)),
                            )?;
                            assert!(exited.is_some(), "fixture must exit before probe returns");
                            Ok(exited)
                        } else {
                            wait_harness(child, timeout)
                        }
                    },
                )
            });
            if let Some(started) = started.take() {
                let _ = started.send(result.clone());
            }
            finished_tx.send(result).unwrap();
        });
        Self {
            root,
            instance,
            started: Some(started_rx),
            finished,
            worker: Some(worker),
            attempts,
            spawned,
            resets,
            transition,
            probe_entered,
            probe_release: Some(probe_release),
        }
    }

    fn acknowledge(&mut self) {
        self.probe_entered
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("fixture must spawn, register, and enter the startup probe");
        self.started
            .take()
            .unwrap()
            .try_recv()
            .expect("spawn acknowledgement must precede the blocked startup probe")
            .expect("fixture must spawn and register");
    }

    fn release_probe(&mut self) {
        if let Some(release) = self.probe_release.take() {
            let _ = release.send(());
        }
    }

    /// 等待日志里出现全部片段：deadline 是「多久没有新进展」，不是绝对上限。
    ///
    /// fixture 一口气写满两根管道（约 1 MiB），CI 上读端调度快慢能差一个数量级；
    /// 固定 6 秒绝对等待会把「慢」判成「挂」（issue #1384）。这里每看到日志增长就
    /// 重新计时，真卡死（不再增长）才失败，并把已读字节数带进失败信息。
    fn wait_for_log(&self, needles: &[&str]) {
        const IDLE_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);
        let log = self.root.path().join("dsh-web.log");
        let mut seen = 0usize;
        let mut deadline = std::time::Instant::now() + IDLE_LIMIT;
        loop {
            let text = fs::read_to_string(&log).unwrap_or_default();
            if needles.iter().all(|needle| text.contains(needle)) {
                return;
            }
            if text.len() > seen {
                seen = text.len();
                deadline = std::time::Instant::now() + IDLE_LIMIT;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "supervisor fixture log stalled at {seen} bytes without {:?}",
                needles
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// 等待 supervisor 释放核心转换锁：直接等这把锁（带上界），不再轮询布尔状态。
    ///
    /// 守卫的释放顺序是「启动守卫 → 转换锁」，因此拿到锁即等于 `launching` 已复位，
    /// 既是有明确上界的事件等待，也不再依赖轮询间隔的运气。
    fn wait_transition_released(&self) {
        let guard = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(20), self.transition.lock())
                    .await
            })
            .expect("supervisor must release the core transition");
        drop(guard);
    }

    fn cancel(&self) -> Result<(), String> {
        let owned = {
            let mut slot = self
                .instance
                .process
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            self.instance.launching.store(false, Ordering::SeqCst);
            slot.take()
        };
        if let Some(owned) = owned {
            #[cfg(windows)]
            {
                use std::os::windows::io::AsRawHandle;
                super::super::process::terminate_windows_process(
                    owned.pid,
                    owned.handle.as_raw_handle(),
                    super::super::process::kill_pid_tree,
                )?;
            }
            #[cfg(unix)]
            super::super::process::kill_pid_tree(owned.pid);
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), String> {
        self.release_probe();
        let result = self
            .finished
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("supervisor must finish and reap its child");
        self.worker.take().unwrap().join().unwrap();
        result
    }
}

impl Drop for SupervisedNode {
    fn drop(&mut self) {
        self.release_probe();
        let _ = self.cancel();
        if let Some(worker) = self.worker.take().filter(|worker| worker.is_finished()) {
            let _ = worker.join();
        }
    }
}

fn assert_reader_failure_is_reaped(reader: usize) {
    let mut fixture = SupervisedNode::with_probe("setTimeout(()=>{},60000)", reader, false);
    let error = fixture.finish().unwrap_err();
    assert_eq!(
        error,
        "PROCESS_START_FAILED: spawn output reader: injected output reader spawn failure"
    );
    assert_eq!(
        fixture.started.take().unwrap().blocking_recv().unwrap(),
        Err(error)
    );
    assert_eq!(fixture.attempts.load(Ordering::SeqCst), 1);
    assert!(fixture.instance.process.lock().unwrap().is_none());
    assert!(!fixture.root.path().join("harness.pid").exists());
    assert!(!fixture.instance.launching.load(Ordering::SeqCst));
    assert!(fixture.transition.try_lock().is_ok());
    let spawned = fixture.spawned.lock().unwrap();
    let owned = spawned.as_ref().expect("fixture must create a real child");
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        assert_eq!(
            // nosemgrep
            unsafe {
                windows_sys::Win32::System::Threading::WaitForSingleObject(
                    owned.handle.as_raw_handle(),
                    0,
                )
            },
            windows_sys::Win32::Foundation::WAIT_OBJECT_0,
            "failed reader setup must confirm the exact process exited"
        );
    }
    #[cfg(unix)]
    {
        let mut status = 0;
        // nosemgrep
        assert_eq!(unsafe { libc::kill(owned.pid as libc::pid_t, 0) }, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
        assert_eq!(
            // nosemgrep
            unsafe { libc::waitpid(owned.pid as libc::pid_t, &mut status, libc::WNOHANG) },
            -1
        );
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
    }
}

#[test]
fn supervisor_reaps_child_when_first_output_reader_spawn_fails() {
    assert_reader_failure_is_reaped(1);
}

#[test]
fn supervisor_reaps_child_when_second_output_reader_spawn_fails() {
    assert_reader_failure_is_reaped(2);
}

#[test]
fn supervisor_acknowledges_while_startup_probe_is_blocked() {
    let mut fixture = SupervisedNode::new("process.exit(0)");
    fixture.acknowledge();
    assert_eq!(
        fixture.finished.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    );
    fixture.release_probe();
    fixture.finish().unwrap();
    assert!(fixture.instance.process.lock().unwrap().is_none());
}

#[test]
fn supervisor_acknowledges_before_probe_and_drains_both_full_pipes() {
    let mut fixture = SupervisedNode::new(
        "const fs=require('fs'); const chunk='x'.repeat(1024)+'\\n'; for(let i=0;i<512;i++){fs.writeSync(1,'OUT:'+chunk);fs.writeSync(2,'ERR:'+chunk)} fs.writeSync(1,'STDOUT_DONE\\n');fs.writeSync(2,'STDERR_DONE\\n');setTimeout(()=>{},10000)",
    );
    fixture.acknowledge();
    let pid = fixture
        .instance
        .process
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .pid;
    assert_eq!(
        fs::read_to_string(fixture.root.path().join("harness.pid")).unwrap(),
        pid.to_string()
    );
    assert!(fixture.instance.launching.load(Ordering::SeqCst));
    assert!(fixture.transition.try_lock().is_err());
    fixture.wait_for_log(&["STDOUT_DONE", "STDERR_DONE"]);
    let output = fs::read_to_string(fixture.root.path().join("dsh-web.log")).unwrap();
    assert_eq!(output.matches("OUT:").count(), 512);
    assert_eq!(output.matches("ERR:").count(), 512);
    fixture.release_probe();
    fixture.wait_transition_released();
    assert!(!fixture.instance.launching.load(Ordering::SeqCst));
    assert!(fixture.instance.process.lock().unwrap().is_some());
    fixture.cancel().unwrap();
    fixture.finish().unwrap();
    assert!(fixture.instance.process.lock().unwrap().is_none());
}

#[test]
fn supervisor_retries_only_duplicate_code_one_at_most_twice() {
    for (script, attempts, resets) in [
        (
            "require('fs').writeSync(2,'duplicate loader entry id: fixture\\n');process.exit(1)",
            3,
            2,
        ),
        (
            "require('fs').writeSync(2,'Error: EADDRINUSE\\n');process.exit(1)",
            1,
            0,
        ),
        (
            "require('fs').writeSync(2,'duplicate loader entry id: fixture\\n');process.exit(0)",
            1,
            0,
        ),
    ] {
        let mut fixture = SupervisedNode::with_probe(script, 0, true);
        fixture.acknowledge();
        fixture.finish().unwrap();
        assert_eq!(
            fixture.attempts.load(Ordering::SeqCst),
            attempts,
            "{script}"
        );
        assert_eq!(fixture.resets.load(Ordering::SeqCst), resets, "{script}");
        assert!(fixture.instance.process.lock().unwrap().is_none());
        assert!(!fixture.instance.launching.load(Ordering::SeqCst));
        assert_eq!(
            *fixture.instance.status.lock().unwrap(),
            status::Status::Stopped
        );
        assert!(fixture.transition.try_lock().is_ok());
    }
}

#[test]
fn supervisor_releases_ownership_and_guards_when_retry_spawn_fails() {
    let mut fixture = SupervisedNode::with_probe(
        "const fs=require('fs');fs.writeFileSync('fail-next-spawn','1');fs.writeSync(2,'duplicate loader entry id: fixture\\n');process.exit(1)",
        0,
        true,
    );
    fixture.acknowledge();
    assert_eq!(
        fixture.finish().unwrap_err(),
        "PROCESS_START_FAILED: fixture retry spawn failure"
    );
    assert_eq!(fixture.attempts.load(Ordering::SeqCst), 2);
    assert_eq!(fixture.resets.load(Ordering::SeqCst), 1);
    assert!(fixture.instance.process.lock().unwrap().is_none());
    assert_eq!(
        *fixture.instance.status.lock().unwrap(),
        status::Status::Stopped
    );
    fixture.wait_transition_released();
    assert!(!fixture.instance.launching.load(Ordering::SeqCst));
}

#[test]
fn stopping_during_probe_cancels_retry_without_invalidating_monitor_handle() {
    let mut fixture = SupervisedNode::new(
        "require('fs').writeSync(2,'duplicate loader entry id: fixture\\n');setTimeout(()=>{},10000)",
    );
    fixture.acknowledge();
    fixture.wait_for_log(&["duplicate loader entry"]);
    assert!(fixture.instance.launching.load(Ordering::SeqCst));
    fixture.cancel().unwrap();
    if let Err(error) = fixture.finish() {
        assert_eq!(error, "STARTUP_CANCELLED: Harness launch was stopped");
    }
    assert_eq!(fixture.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.resets.load(Ordering::SeqCst), 0);
    assert!(fixture.instance.process.lock().unwrap().is_none());
    assert!(!fixture.instance.launching.load(Ordering::SeqCst));
    assert!(fixture.transition.try_lock().is_ok());
}

/// 端口自愈（issue #91）：自动避让递增遗留的非默认端口，在回落目标空闲时
/// 回落到目标（默认端口或用户手动端口），回落目标被占时维持当前端口。
#[test]
fn heal_port_returns_target_when_free() {
    // 自动递增遗留 3084，默认 3080 空闲 → 回落默认端口
    assert_eq!(resolve_heal_port(3084, 3080, true), 3080);
    // 用户手动 9090 空闲 → 回落用户值
    assert_eq!(resolve_heal_port(9091, 9090, true), 9090);
}

#[test]
fn heal_port_keeps_current_when_target_busy_or_aligned() {
    // 回落目标被占 → 维持当前端口（留给 find_available_port 逐级递增）
    assert_eq!(resolve_heal_port(3084, 3080, false), 3084);
    // 当前端口即回落目标（已是最优）→ 不变
    assert_eq!(resolve_heal_port(3080, 3080, true), 3080);
    assert_eq!(resolve_heal_port(3080, 3080, false), 3080);
}
