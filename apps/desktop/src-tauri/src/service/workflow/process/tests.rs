use super::*;

/// 测试内默认档案的显式句柄；带档案的测试直接构造 `ProfileCtx::for_profile`。
#[cfg(windows)]
fn test_ctx() -> ProfileCtx {
    ProfileCtx::for_profile(crate::service::profile::DEFAULT_PROFILE)
}

#[tokio::test]
async fn stop_keeps_instance_effects_scoped_without_waiting_for_another_profiles_port() {
    use crate::service::{profile, workflow::instances};
    use tauri::utils::config::AppDirectoriesOverride;

    const CHILD: &str = "DSH_TEST_STOP_PROFILE";
    if std::env::var_os(CHILD).is_none() {
        let scratch = tempfile::tempdir().unwrap();
        // nosemgrep
        let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "service::workflow::process::tests::stop_keeps_instance_effects_scoped_without_waiting_for_another_profiles_port", "--nocapture"])
            .env(CHILD, scratch.path())
            .env("HOME", scratch.path())
            .env("USERPROFILE", scratch.path())
            .env("APPDATA", scratch.path().join("AppData/Roaming"))
            .env("LOCALAPPDATA", scratch.path().join("AppData/Local"))
            .env("XDG_DATA_HOME", scratch.path().join(".local/share"))
            .env("DSH_HOME", scratch.path().join(".dsh"))
            .env("DSH_E2E_HOME", scratch.path())
            .env("TAURI_WEBDRIVER_PORT", "4445")
            .env_remove("DSH_CLI_PATH")
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let output = tokio::time::timeout(std::time::Duration::from_secs(30), command.output())
            .await
            .expect("isolated stop regression timed out")
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let root = std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
    for directory in ["AppData/Roaming", "AppData/Local", ".local/share"] {
        fs::create_dir_all(root.join(directory)).unwrap();
    }
    let mut context = tauri::test::mock_context(tauri::test::noop_assets());
    context.config_mut().app.app_directories_override =
        Some(AppDirectoriesOverride::Root(root.join("store")));
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::default().build())
        .build(context)
        .unwrap();
    let app = app.handle();
    for id in ["profile-a", "profile-b"] {
        fs::create_dir_all(profile::profile_dir_of(app, id)).unwrap();
    }
    profile::set_active(app, "profile-a").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    config::update_store_dat_setting(app, |setting| setting.port = port);
    let owned = OwnedProcess {
        pid: std::process::id(),
        #[cfg(target_os = "linux")]
        start_time: None,
        #[cfg(windows)]
        handle: {
            use std::os::windows::io::FromRawHandle;
            use windows_sys::Win32::System::Threading::{
                OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
                PROCESS_TERMINATE,
            };
            // nosemgrep
            let handle = unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE,
                    0,
                    std::process::id(),
                )
            };
            assert!(!handle.is_null(), "{}", std::io::Error::last_os_error());
            // nosemgrep
            Arc::new(unsafe { OwnedHandle::from_raw_handle(handle) })
        },
    };
    let marker_a = {
        let ctx = ProfileCtx::for_profile("profile-a");
        *ctx.instance().process.lock().unwrap() = Some(owned);
        *ctx.instance().port.lock().unwrap() = Some(port);
        launch_guard(&ctx).store(true, Ordering::SeqCst);
        status::set_status(&ctx, status::Status::Running);
        harness_pid_path(app, Some("profile-a"))
        };
    fs::write(&marker_a, "profile-a marker").unwrap();

    for explicit_scope in [true, false] {
        if !explicit_scope {
            profile::set_active(app, "profile-b").unwrap();
        }
        let marker_b = {
            let ctx = ProfileCtx::for_profile("profile-b");
            assert!(!has_owned_process(&ctx));
            assert_eq!(*ctx.instance().port.lock().unwrap(), None);
            assert_eq!(ctx.port(app), port);
            launch_guard(&ctx).store(true, Ordering::SeqCst);
            status::set_status(&ctx, status::Status::Starting);
            harness_pid_path(app, Some("profile-b"))
                };
        fs::write(&marker_b, "profile-b marker").unwrap();
        let deadline = std::time::Duration::from_secs(if cfg!(windows) { 10 } else { 1 });
        tokio::time::timeout(deadline, async {
            if explicit_scope {
                let scoped_ctx = instances::ProfileCtx::for_profile("profile-b");
                stop(&scoped_ctx, app.clone()).await
            } else {
                let active_ctx =
                    instances::ProfileCtx::for_profile(profile::active_profile(app));
                stop(&active_ctx, app.clone()).await
            }
        })
        .await
        .expect("unowned profile stop waited for another profile's occupied port")
        .unwrap();

        assert!(!marker_b.exists());
        {
            let ctx = ProfileCtx::for_profile("profile-b");
            assert!(!has_owned_process(&ctx));
            assert!(!launch_guard(&ctx).load(Ordering::SeqCst));
            assert_eq!(status::get_status(&ctx), status::Status::Stopped);
                };
        assert_eq!(fs::read_to_string(&marker_a).unwrap(), "profile-a marker");
        {
            let ctx = ProfileCtx::for_profile("profile-a");
            assert_eq!(owned_process_pid(&ctx), Some(std::process::id()));
            assert!(launch_guard(&ctx).load(Ordering::SeqCst));
            assert_eq!(status::get_status(&ctx), status::Status::Running);
            assert_eq!(ctx.port(app), port);
                };
        let connection =
            std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).unwrap();
        drop(listener.accept().unwrap());
        drop(connection);
    }
    {
        let ctx = ProfileCtx::for_profile("profile-a");
        ctx.instance().process.lock().unwrap().take();
        };
}

#[test]
fn stop_instance_without_app_cancels_an_unowned_launch() {
    let root = tempfile::tempdir().unwrap();
    let marker = root.path().join("harness.pid");
    fs::write(&marker, "stale marker").unwrap();
    {
        let ctx = ProfileCtx::for_profile("stop-without-app-test");
        launch_guard(&ctx).store(true, Ordering::SeqCst);
        assert!(!has_owned_process(&ctx));
        assert_eq!(
            stop_instance_at(
                &ctx,
                &marker,
                0,
                #[cfg(windows)]
                &root.path().join("entry.js"),
            ),
            Ok(())
        );
        assert!(!launch_guard(&ctx).load(Ordering::SeqCst));
        assert!(!has_owned_process(&ctx));
        };
    assert_eq!(marker.exists(), !cfg!(windows));
}

#[test]
fn exit_closes_registration_before_stop_but_installer_keeps_restarts_available() {
    let source = include_str!("stop.rs");
    let exit = source
        .split("pub fn stop_on_exit(")
        .nth(1)
        .unwrap()
        .split("#[cfg(test)]")
        .next()
        .unwrap();
    assert!(
        exit.find("super::instances::begin_shutdown();").unwrap()
            < exit.find("stop_for_installer(app_handle)").unwrap()
    );
    let installer = source
        .split("fn stop_instance_for_installer(")
        .nth(1)
        .unwrap()
        .split("pub fn stop_on_exit(")
        .next()
        .unwrap();
    assert!(installer.contains("stop_instance_at("));
    assert!(!installer.contains("begin_shutdown"));
}

#[test]
fn orphan_port_reclaim_preserves_every_registered_profile_process() {
    let source = include_str!("win_stop.rs");
    let reclaim = source
        .split("pub fn reclaim_orphan_port(")
        .nth(1)
        .unwrap()
        .split("#[cfg(windows)]\n#[derive")
        .next()
        .unwrap();
    assert!(
        reclaim.find("super::super::instances::all_contexts()").unwrap()
            < reclaim
                .find("windows_process_snapshot(Some(pid), None)")
                .unwrap()
    );
    assert!(
        reclaim
            .contains("owned_process_pid(other) == Some(pid)")
    );
}

/// 构造一个测试用 `OwnedProcess`（跨平台处理 Windows 句柄字段）。
#[cfg(windows)]
fn test_owned(pid: u32) -> OwnedProcess {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::System::Threading::CreateEventW;

    // nosemgrep
    let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
    assert!(!handle.is_null(), "{}", std::io::Error::last_os_error());
    OwnedProcess {
        pid,
        // nosemgrep
        handle: Arc::new(unsafe { OwnedHandle::from_raw_handle(handle) }),
    }
}
#[cfg(not(windows))]
fn test_owned(pid: u32) -> OwnedProcess {
    OwnedProcess {
        pid,
        #[cfg(target_os = "linux")]
        start_time: None,
    }
}

#[test]
fn owned_ready_url_comes_from_real_process_stdout_without_http_probes() {
    let app_services = AppServices::default();
    use std::time::{Duration, Instant};
    let Some(node) = crate::service::workflow::test_runtime_executable() else {
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let mut child = Command::new(node)
        .args(["-e", r#"process.stderr.write('dsh web: http://127.0.0.1:41010/?token=stderr\n'); process.stdout.write('Starting plugins...\ndsh web: http://127.0.0.1:41010/?token=owned-ready\r\n')"#])
        .env("DSH_E2E_HOME", root.path())
        .env("ELECTRON_RUN_AS_NODE", "1")
        .env("NODE_OPTIONS", "")
        .env("NODE_PATH", "")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn().unwrap();
    {
        let ctx = ProfileCtx::for_profile("owned-stdout-ready");
        let instance = ctx.instance();
        ctx.set_port(41010);
        instance.launching.store(true, Ordering::SeqCst);
        register_owned_process(&ctx, None, || {
            let signature = super::super::utils::spawn_output_readers(&ctx,
                &app_services.workflow, 
                child.stdout.take(),
                child.stderr.take(),
                root.path().join("stdout.log"),
            )
            .unwrap();
            Ok((test_owned(child.id()), signature))
        })
        .unwrap()
        .unwrap();
        child.wait().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while super::super::auth::launch_url(&ctx, 41010).is_err()
            && Instant::now() < deadline
        {
            std::thread::yield_now();
        }
        assert_eq!(
            super::super::auth::launch_url(&ctx, 41010).unwrap(),
            "http://127.0.0.1:41010/?token=owned-ready"
        );
        assert!(
            super::super::auth::launch_url(&ctx, 41011)
                .unwrap_err()
                .starts_with("HARNESS_NOT_READY")
        );
        {
            let ctx = ProfileCtx::for_profile("owned-stdout-other-profile");
            assert!(
                super::super::auth::launch_url(&ctx, 41010)
                    .unwrap_err()
                    .starts_with("HARNESS_NOT_OWNED")
            );
                };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let health = runtime
            .block_on(super::super::health::proxy_health_check(&ctx, 41010))
            .unwrap();
        assert_eq!(health.status, "healthy - Harness process ready");
        assert_eq!(health.boot_html, "");
        assert_eq!(health.service_url, "http://127.0.0.1:41010");
        on_owned_process_exit_at(&ctx, child.id(), |_| Some(0), |_| {}).unwrap();
        assert!(
            super::super::auth::launch_url(&ctx, 41010)
                .unwrap_err()
                .starts_with("HARNESS_NOT_OWNED")
        );
        };
}

#[test]
fn old_logs_and_stderr_cannot_replace_the_current_stdout_ready_signal() {
    let app_services = AppServices::default();
    use std::io::Cursor;
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("dsh-web.log");
    fs::write(&log, "dsh web: http://127.0.0.1:41013/?token=old-log\n").unwrap();
    fs::write(
        root.path().join("dsh-web.log.1"),
        "dsh web: http://127.0.0.1:41013/?token=old-rotated\n",
    )
    .unwrap();
    {
        let ctx = ProfileCtx::for_profile("stdout-ready-required");
        let instance = ctx.instance();
        ctx.set_port(41013);
        instance.launching.store(true, Ordering::SeqCst);
        let drained = register_owned_process(&ctx, None, || {
            let drained = super::super::utils::spawn_output_readers(&ctx,
                &app_services.workflow, 
                Some(Cursor::new(b"Starting plugins...\n".to_vec())),
                Some(Cursor::new(
                    b"dsh web: http://127.0.0.1:41013/?token=stderr\n".to_vec(),
                )),
                log,
            )
            .unwrap();
            Ok((test_owned(43), drained))
        })
        .unwrap()
        .unwrap();
        assert!(
            !drained
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap()
        );
        assert!(
            super::super::auth::launch_url(&ctx, 41013)
                .unwrap_err()
                .starts_with("HARNESS_NOT_READY")
        );
        take_owned_process(&ctx).unwrap();
        };
}

#[test]
fn late_stdout_cannot_ready_or_replace_a_new_process_generation() {
    let app_services = AppServices::default();
    use std::io::{Cursor, Write};
    use std::net::{TcpListener, TcpStream};
    use std::time::{Duration, Instant};
    let root = tempfile::tempdir().unwrap();
    {
        let ctx = ProfileCtx::for_profile("late-stdout-generation");
        let instance = ctx.instance();
        ctx.set_port(41012);
        instance.launching.store(true, Ordering::SeqCst);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut output = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stdout, _) = listener.accept().unwrap();
        register_owned_process(&ctx, None, || {
            super::super::utils::spawn_output_readers(&ctx, &app_services.workflow, 
                Some(stdout),
                None::<Cursor<Vec<u8>>>,
                root.path().join("old.log"),
            )
            .unwrap();
            Ok((test_owned(41), ()))
        })
        .unwrap()
        .unwrap();
        let previous_generation = instance.launch_url.lock().unwrap().clone();
        register_owned_process(&ctx, Some(41), || {
            assert!(
                instance
                    .launch_url
                    .lock()
                    .unwrap()
                    .lock()
                    .unwrap()
                    .is_none()
            );
            Ok((test_owned(42), ()))
        })
        .unwrap()
        .unwrap();
        output
            .write_all(b"dsh web: http://127.0.0.1:41012/?token=stale\n")
            .unwrap();
        drop(output);
        let deadline = Instant::now() + Duration::from_secs(5);
        while previous_generation.lock().unwrap().is_none() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(
            previous_generation.lock().unwrap().as_ref().unwrap().1,
            "http://127.0.0.1:41012/?token=stale"
        );
        assert!(
            super::super::auth::launch_url(&ctx, 41012)
                .unwrap_err()
                .starts_with("HARNESS_NOT_READY")
        );
        super::super::utils::spawn_output_readers(&ctx, &app_services.workflow, 
            Some(Cursor::new(
                b"dsh web: http://127.0.0.1:41012/?token=current\n".to_vec(),
            )),
            None::<Cursor<Vec<u8>>>,
            root.path().join("current.log"),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while super::super::auth::launch_url(&ctx, 41012).is_err()
            && Instant::now() < deadline
        {
            std::thread::yield_now();
        }
        assert_eq!(
            super::super::auth::launch_url(&ctx, 41012).unwrap(),
            "http://127.0.0.1:41012/?token=current"
        );
        assert!(on_owned_process_exit_at(&ctx, 41, |_| Some(0), |_| {}).is_none());
        assert_eq!(
            super::super::auth::launch_url(&ctx, 41012).unwrap(),
            "http://127.0.0.1:41012/?token=current"
        );
        take_owned_process(&ctx).unwrap();
        assert!(
            super::super::auth::launch_url(&ctx, 41012)
                .unwrap_err()
                .starts_with("HARNESS_NOT_OWNED")
        );
        };
}

/// 退出监视线程只能清掉「与自己 PID 匹配」的登记，不许误清刚启动的新进程，
/// 也不许重复取出（幂等）。回归 WARN-6 合并引入的回退。
#[test]
fn owned_process_take_if_only_matches_pid() {
    // 匹配的 PID 才可取出，且取走后槽清空
    let mut slot = Some(test_owned(42));
    let taken = take_owned_process_if_matching(&mut slot, 42);
    assert_eq!(taken.map(|p| p.pid), Some(42));
    assert!(slot.is_none());

    // PID 不匹配（旧进程 41 退出）时禁止取出/清空新进程（新进程 42）
    let mut slot = Some(test_owned(42));
    let taken = take_owned_process_if_matching(&mut slot, 41);
    assert!(taken.is_none());
    assert_eq!(slot.as_ref().map(|p| p.pid), Some(42));

    // 幂等：已清空后再次取出返回 None
    let mut slot: Option<OwnedProcess> = None;
    assert!(take_owned_process_if_matching(&mut slot, 42).is_none());
}

#[test]
fn exit_diagnostics_finish_before_ownership_loss_is_observable() {
    use std::sync::mpsc;
    use std::time::Duration;

    let profile = "exit-diagnostics-test";
    let app = tauri::test::mock_app();
    let root = tempfile::tempdir().unwrap();
    let marker = root.path().join("fatal-report.log");
    let instance = super::super::instances::instance_of(profile);
    *instance.process.lock().unwrap() = Some(test_owned(42));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let timeout = Duration::from_secs(5);

    std::thread::scope(|scope| {
        let callback_marker = marker.clone();
        let handle = app.handle().clone();
        let exit = scope.spawn(move || {
            {
                let ctx = ProfileCtx::for_profile(profile);
                on_owned_process_exit(&ctx, &handle, 42, |_| {
                    entered_tx.send(()).unwrap();
                    resume_rx.recv_timeout(timeout).unwrap();
                    fs::write(callback_marker, "ERROR HARNESS_FATAL_REPORT: fatal.json\n")
                        .unwrap();
                    Some(1)
                })
                        }
        });
        entered_rx.recv_timeout(timeout).unwrap();
        let callback_holds_ownership = matches!(
            instance.process.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        );
        let observer = scope.spawn(|| {
            {
                let ctx = ProfileCtx::for_profile(profile);
                (has_owned_process(&ctx), marker.is_file())
                        }
        });
        resume_tx.send(()).unwrap();
        assert_eq!(exit.join().unwrap().map(|owned| owned.pid), Some(42));
        assert!(callback_holds_ownership);
        assert_eq!(observer.join().unwrap(), (false, true));
    });
}

#[test]
fn registration_rejects_cancelled_launch_and_replaces_only_expected_pid() {
    {
        let ctx = ProfileCtx::for_profile("registration-test");
        let launching = launch_guard(&ctx);
        launching.store(true, Ordering::SeqCst);
        assert!(take_owned_process(&ctx).is_none());
        assert!(!launching.load(Ordering::SeqCst));
        assert!(
            register_owned_process::<()>(&ctx, None, || panic!("cancelled spawn"))
                .unwrap()
                .is_none()
        );
        assert_eq!(owned_process_pid(&ctx), None);
        launching.store(true, Ordering::SeqCst);
        assert_eq!(
            register_owned_process(&ctx, None, || Ok((test_owned(41), 41))).unwrap(),
            Some(41)
        );
        assert_eq!(
            register_owned_process(&ctx, Some(41), || Ok((test_owned(42), 42))).unwrap(),
            Some(42)
        );
        assert!(
            register_owned_process::<()>(&ctx, Some(41), || panic!("stale retry spawn"))
                .unwrap()
                .is_none()
        );
        assert_eq!(owned_process_pid(&ctx), Some(42));
        assert_eq!(
            register_owned_process::<()>(&ctx, Some(42), || Err("spawn failed".into()))
                .unwrap_err(),
            "spawn failed"
        );
        assert_eq!(owned_process_pid(&ctx), Some(42));
        assert_eq!(take_owned_process(&ctx).map(|owned| owned.pid), Some(42));
        assert!(
            register_owned_process::<()>(&ctx, Some(42), || {
                panic!("cancelled retry spawn")
            })
                .unwrap()
                .is_none()
        );
        assert_eq!(owned_process_pid(&ctx), None);
        };
}

#[test]
fn shutdown_gate_rejects_every_profile_after_inflight_registration() {
    use std::sync::{Mutex, TryLockError, mpsc};
    use std::time::Duration;

    let shutdown = Mutex::new(false);
    let first = super::super::instances::Instance::default();
    let second = super::super::instances::Instance::default();
    first.launching.store(true, Ordering::SeqCst);
    second.launching.store(true, Ordering::SeqCst);
    let (entered_tx, entered_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let timeout = Duration::from_secs(5);
    std::thread::scope(|scope| {
        let first = &first;
        let shutdown = &shutdown;
        let registration = scope.spawn(move || {
            register_owned_process_at(first, shutdown, None, || {
                entered_tx.send(()).unwrap();
                resume_rx.recv_timeout(timeout).unwrap();
                Ok((test_owned(41), 41))
            })
        });
        entered_rx.recv_timeout(timeout).unwrap();
        let holds_gate = matches!(shutdown.try_lock(), Err(TryLockError::WouldBlock));
        let holds_slot = matches!(first.process.try_lock(), Err(TryLockError::WouldBlock));
        let shutdown_thread = scope.spawn(move || {
            super::super::instances::begin_shutdown_at(shutdown);
        });
        resume_tx.send(()).unwrap();
        assert_eq!(registration.join().unwrap().unwrap(), Some(41));
        shutdown_thread.join().unwrap();
        assert!(holds_gate && holds_slot);
    });
    assert!(
        register_owned_process_at::<()>(&first, &shutdown, Some(41), || {
            panic!("shutdown must reject an existing profile retry")
        })
        .unwrap()
        .is_none()
    );
    assert!(
        register_owned_process_at::<()>(&second, &shutdown, None, || {
            panic!("shutdown must reject another profile's first launch")
        })
        .unwrap()
        .is_none()
    );
    assert_eq!(
        first
            .process
            .lock()
            .unwrap()
            .as_ref()
            .map(|owned| owned.pid),
        Some(41)
    );
    assert!(second.process.lock().unwrap().is_none());
}

#[test]
fn launch_guard_clears_its_own_profile_outside_original_scope() {
    let guard = {
        let ctx = ProfileCtx::for_profile("guard-owner-test");
        let launching = launch_guard(&ctx);
        launching.store(true, Ordering::SeqCst);
        LaunchGuard(launching)
        };
    {
        let ctx = ProfileCtx::for_profile("guard-drop-test");
        let launching = launch_guard(&ctx);
        launching.store(true, Ordering::SeqCst);
        drop(guard);
        assert!(launching.load(Ordering::SeqCst));
        assert!(
            !super::super::instances::instance_of("guard-owner-test")
                .launching
                .load(Ordering::SeqCst)
        );
        launching.store(false, Ordering::SeqCst);
        };
}

#[test]
fn exit_holds_ownership_until_status_commit_and_preserves_new_registration() {
    use std::sync::mpsc;
    use std::time::Duration;

    let profile = "exit-status-commit-test";
    let instance = super::super::instances::instance_of(profile);
    instance.launching.store(true, Ordering::SeqCst);
    *instance.process.lock().unwrap() = Some(test_owned(41));
    let mut status_guard = instance.status.lock().unwrap();
    *status_guard = status::Status::Running;
    let (exiting_tx, exiting_rx) = mpsc::channel();
    let (observed_tx, observed_rx) = mpsc::channel();
    let (notified_tx, notified_rx) = mpsc::channel();
    let timeout = std::time::Duration::from_secs(5);

    std::thread::scope(|scope| {
        let exit = scope.spawn(move || {
            {
                let ctx = ProfileCtx::for_profile(profile);
                on_owned_process_exit_at(&ctx, 
                    41,
                    |_| {
                        exiting_tx.send(()).unwrap();
                        Some(1)
                    },
                    |payload| {
                        assert_eq!(owned_process_pid(&ctx), None);
                        assert_eq!(status::get_status(&ctx), status::Status::Stopped);
                        notified_tx.send(payload).unwrap();
                    },
                )
                        }
        });
        exiting_rx.recv_timeout(timeout).unwrap();
        let observer_instance = instance.clone();
        let observer = scope.spawn(move || {
            let guard = observer_instance.process.lock().unwrap();
            observed_tx.send(guard.is_none()).unwrap();
        });
        let blocked_until_commit = observed_rx
            .recv_timeout(Duration::from_millis(100))
            .is_err();
        drop(status_guard);
        assert_eq!(exit.join().unwrap().map(|owned| owned.pid), Some(41));
        assert!(observed_rx.recv_timeout(timeout).unwrap());
        observer.join().unwrap();
        assert!(
            blocked_until_commit,
            "ownership must stay locked until Stopped is committed"
        );
        assert_eq!(
            notified_rx.recv_timeout(timeout).unwrap(),
            HarnessProcessExitedPayload {
                pid: 41,
                exit_code: Some(1)
            }
        );
    });

    {
        let ctx = ProfileCtx::for_profile(profile);
        assert_eq!(status::get_status(&ctx), status::Status::Stopped);
        assert!(
            register_owned_process(&ctx, None, || Ok((test_owned(42), ())))
                .unwrap()
                .is_some()
        );
        status::set_status(&ctx, status::Status::Running);
        assert!(
            on_owned_process_exit_at(&ctx, 
                41,
                |_| panic!("stale exit must not report"),
                |_| panic!("stale exit must not notify"),
            )
            .is_none()
        );
        assert_eq!(owned_process_pid(&ctx), Some(42));
        assert_eq!(status::get_status(&ctx), status::Status::Running);
        take_owned_process(&ctx);
        };
}

/// 退出载荷保留退出码（含 0），无法取得时显式序列化为 null。
#[test]
fn harness_process_exit_payload_serializes_exit_code() {
    let with_code = serde_json::to_value(HarnessProcessExitedPayload {
        pid: 42,
        exit_code: Some(0),
    })
    .expect("serialize process exit payload");
    assert_eq!(with_code, serde_json::json!({ "pid": 42, "exitCode": 0 }));

    let without_code = serde_json::to_value(HarnessProcessExitedPayload {
        pid: 43,
        exit_code: None,
    })
    .expect("serialize process exit payload");
    assert_eq!(
        without_code,
        serde_json::json!({ "pid": 43, "exitCode": null })
    );
}

/// 信号终止由启动监视记为负退出码，on_owned_process_exit_at 只还原信号、清空退出码（issue #1490）。
#[test]
fn signal_terminated_exit_clears_the_reported_exit_code() {
    assert_eq!(split_exit_code(Some(signal_exit_code(11))), (None, Some(11)));
    assert_eq!(split_exit_code(Some(signal_exit_code(6))), (None, Some(6)));
    assert_eq!(signal_exit_code(11), -11);
    assert_eq!(split_exit_code(Some(0)), (Some(0), None));
    assert_eq!(split_exit_code(Some(1)), (Some(1), None));
    assert_eq!(split_exit_code(None), (None, None));
}

/// 崩溃日志要把信号号写成可检索的 SIGSEGV/SIGABRT 名字，未知信号保留编号。
#[test]
fn signal_number_maps_to_readable_name() {
    assert_eq!(signal_description(11), "SIGSEGV (signal 11)");
    assert_eq!(signal_description(6), "SIGABRT (signal 6)");
    assert_eq!(signal_description(34), "signal 34");
}

/// 被信号杀死的 Harness 退出仍上报空退出码并复位状态，宿主进程不受影响（issue #1490）。
#[test]
fn signal_terminated_harness_exit_notifies_without_exit_code() {
    let profile = "signal-terminated-exit-test";
    let instance = super::super::instances::instance_of(profile);
    instance.launching.store(true, Ordering::SeqCst);
    *instance.process.lock().unwrap() = Some(test_owned(52));
    {
        let ctx = ProfileCtx::for_profile(profile);
        let mut notified = None;
        let exited =
            on_owned_process_exit_at(
            &ctx,
            52,
            |_| Some(-11),
            |payload| notified = Some(payload),
        );
        assert_eq!(exited.map(|owned| owned.pid), Some(52));
        assert_eq!(
            notified,
            Some(HarnessProcessExitedPayload {
                pid: 52,
                exit_code: None
            })
        );
        assert_eq!(status::get_status(&ctx), status::Status::Stopped);
        assert_eq!(owned_process_pid(&ctx), None);
        };
}

/// 核心转换锁可被多个异步操作按顺序获取，避免两个切换重叠。
#[tokio::test]
async fn core_transition_lock_serializes_operations() {
    let app_services = AppServices::default();
    let first = acquire_core_transition(&app_services.workflow)
        .await
        .expect("first transition lock should be acquired");
    let second = tokio::time::timeout(
        std::time::Duration::from_millis(20),
        acquire_core_transition(&app_services.workflow),
    )
    .await;
    assert!(second.is_err());
    drop(first);
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            acquire_core_transition(&app_services.workflow)
        )
        .await
        .expect("transition lock should be available after release")
        .is_ok()
    );
}

/// 两个切换请求不能重叠：第一个释放转换锁后，第二个才可进入。
#[tokio::test]
async fn overlapping_switches_are_serialized() {
    let app_services = AppServices::default();
    let first = acquire_core_transition(&app_services.workflow)
        .await
        .expect("first transition lock should be acquired");
    let (entered_tx, mut entered_rx) = tokio::sync::mpsc::channel(1);
    let waiter = tokio::spawn(async move {
        let _second = acquire_core_transition(&app_services.workflow).await;
        entered_tx
            .send(())
            .await
            .expect("notify second switch entry");
    });

    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), entered_rx.recv())
            .await
            .is_err()
    );
    drop(first);
    tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
        .await
        .expect("second switch should enter after first releases")
        .expect("second switch task should complete");
}

/// 启动请求不能在切换持锁期间进入：切换完成后启动才可进入并完成登记阶段。
#[tokio::test]
async fn launch_and_switch_overlap_is_serialized() {
    let app_services = AppServices::default();
    let switch_guard = acquire_core_transition(&app_services.workflow)
        .await
        .expect("switch transition lock should be acquired");
    let (entered_tx, mut entered_rx) = tokio::sync::mpsc::channel(1);
    let launcher = tokio::spawn(async move {
        let _launch_guard = acquire_core_transition(&app_services.workflow).await;
        // 模拟启动完成进程登记后才释放转换锁。
        entered_tx
            .send(())
            .await
            .expect("notify launch registration");
    });

    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), entered_rx.recv())
            .await
            .is_err()
    );
    drop(switch_guard);
    tokio::time::timeout(std::time::Duration::from_secs(2), launcher)
        .await
        .expect("launch should enter after switch releases")
        .expect("launch task should complete");
}

/// `ps -axo pid=,command=` 行解析：首列 PID，其余为命令行。
#[test]
fn parse_ps_line_extracts_pid_and_cmdline() {
    // `.lines()` 迭代已去掉行尾换行
    let (pid, cmdline) =
        parse_ps_line("   12345 node /path/to/bin.js --profile web").expect("parse ps line");
    assert_eq!(pid, 12345);
    assert_eq!(cmdline, "node /path/to/bin.js --profile web");
    // 多列空白（PID 与命令之间多个空格）+ 行首空白
    let (pid, cmdline) = parse_ps_line("  67890    sh  -c  sleep 1").expect("parse ps line");
    assert_eq!(pid, 67890);
    assert_eq!(cmdline, "sh  -c  sleep 1");
}

#[test]
fn parse_ps_line_skips_invalid_rows() {
    // 无空白分隔（纯 PID）→ 无法取命令行，跳过
    assert!(parse_ps_line("12345").is_none());
    // PID 不可解析（可能是表头残留）→ 跳过
    assert!(parse_ps_line("PID COMMAND").is_none());
    // 空行 → 跳过
    assert!(parse_ps_line("").is_none());
}

#[test]
fn parse_ps_line_with_parent_and_exclude_owned_descendants() {
    assert_eq!(
        parse_ps_line_with_parent("  101   55  node /x --profile web --port 3080"),
        Some((101, 55, "node /x --profile web --port 3080"))
    );
    assert!(parse_ps_line_with_parent("101 55").is_none());
    assert!(parse_ps_line_with_parent("101 x node").is_none());
    let rows = [
        (101, 55, "node /x --profile web --port 3080"),
        (102, 101, "sh -c node /x --profile web --port 3080"),
        (103, 102, "node /x --profile web --port 3080"),
        (200, 55, "node /x --profile web --port 3081"),
        (201, 200, "node /x --profile web --port 3081"),
    ];
    let excluded = excluded_pid_trees(&rows, &[101]);
    for pid in [101, 102, 103] {
        assert!(excluded.contains(&pid), "owned tree pid {pid} must be excluded");
    }
    for pid in [200, 201] {
        assert!(!excluded.contains(&pid), "orphan pid {pid} must stay sweepable");
    }
}

/// 命令行匹配：argv 整词精确等于 dsh 入口路径才算本应用服务实例。
#[test]
fn harness_cmdline_matches_service_arguments() {
    let bin = "/home/u/.dsh/dependencies/dsh/node_modules/@deepseek-ai/dsh/lib/bin.js";
    assert!(is_harness_command_line(
        &format!("node {bin} --profile web --port 3083"),
        bin
    ));
}

#[test]
fn adoption_matches_only_the_same_profile_and_port() {
    let dsh_bin = "/home/user/.dsh/dependencies/dsh/core.asar/lib/bin.js";
    let cmdline = "/opt/dsh/electron --input-type=module --eval=carrier /home/user/.dsh/dependencies/dsh/core.asar/lib/bin.js --profile desktop --port 3080 --no-open";
    assert!(super::is_adoptable_harness_command_line(cmdline, dsh_bin, "desktop", 3080));
    assert!(!super::is_adoptable_harness_command_line(cmdline, dsh_bin, "work", 3080));
    assert!(!super::is_adoptable_harness_command_line(cmdline, dsh_bin, "desktop", 3081));
    assert!(!super::is_adoptable_harness_command_line(
        &cmdline.replace("--profile desktop", "--profile desktop2"),
        dsh_bin,
        "desktop",
        3080
    ));
    assert!(!super::is_adoptable_harness_command_line(
        "/opt/dsh/electron /home/user/.dsh/dependencies/dsh/core.asar/lib/bin.js plugin add x --profile desktop --port 3080",
        dsh_bin,
        "desktop",
        3080
    ));
}

/// Unix 侧清扫只按入口路径与启动参数匹配命令行，与父进程是否存活无关：垫片/
/// shell 包装层的命令行里同样带着入口路径与服务参数，转发层与其下方的真身会
/// 被分别命中，因此 Windows 上「转发层活着导致真身漏杀」不会在 Unix 出现。
#[test]
fn harness_cmdline_matches_relay_wrapper_arguments() {
    let bin = "/home/u/.dsh/dependencies/dsh/node_modules/@deepseek-ai/dsh/lib/bin.js";
    // 版本管理器垫片（asdf 等）：包装层自身的命令行同样带入口路径与服务参数
    assert!(is_harness_command_line(
        &format!("/home/u/.asdf/shims/node {bin} --profile web --port 3080 --no-open"),
        bin
    ));
    // 真身独立命中：包装层与真身各自被枚举到，任一层被回收都会释放端口
    assert!(is_harness_command_line(
        &format!(
            "/home/u/.asdf/installs/nodejs/22.22.0/bin/node {bin} --profile web --port 3080 --no-open"
        ),
        bin
    ));
}

#[cfg(windows)]
#[test]
fn nvmd_shim_cleanup_preserves_live_hosts_and_releases_orphan_subtrees() {
    use std::os::windows::io::FromRawHandle;
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
        WaitForSingleObject,
    };

    let root = tempfile::Builder::new()
        .prefix("dsh-nvmd 空格-")
        .tempdir()
        .unwrap();
    let shim_source = root.path().join("shim.rs");
    let shim = root.path().join("node.exe");
    fs::write(
        &shim_source,
        r#"
use std::{fs, process::{Command, Stdio}, os::windows::process::CommandExt, time::Duration};
fn main() {
let args: Vec<_> = std::env::args().skip(1).collect();
let command = format!("node \"{}\" {}", args[0], args[1..].join(" "));
let mut child = Command::new("cmd.exe").raw_arg("/C ").raw_arg(command)
    .creation_flags(0x08000000).stdin(Stdio::null()).stdout(Stdio::null())
    .stderr(Stdio::null()).spawn().unwrap();
fs::write("relay.pid", child.id().to_string()).unwrap();
child.wait().unwrap();
std::thread::sleep(Duration::from_secs(60));
}
"#,
    )
    .unwrap();
    let compiled = Command::new("rustc")
        .arg(&shim_source)
        .arg("--crate-name=nvmd_shim_fixture")
        .arg("-o")
        .arg(&shim)
        .creation_flags(0x08000000)
        .output()
        .unwrap();
    assert!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );

    for mode in ["hosted", "sweep", "port"] {
        let case = root.path().join(mode);
        let core = case.join("dependencies").join("dsh");
        let bin = core.join("lib").join("bin.js");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::write(&bin, r#"
const fs = require('fs');
const mcp = require('child_process').spawn(process.execPath, ['-e', 'setTimeout(() => {}, 60000)'], {stdio: 'ignore'});
require('net').createServer().listen(0, '127.0.0.1', function () {
fs.writeFileSync('ready.json', JSON.stringify({pid: process.pid, mcp: mcp.pid, port: this.address().port}));
});
setTimeout(() => process.exit(0), 60000);
"#).unwrap();
        let shim_pid_file = case.join("shim.pid");
        let mut hosted = None;
        let mut handles: Vec<(u32, OwnedHandle)> = Vec::new();
        let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let shim_pid = if mode == "hosted" {
                let child = Command::new(&shim)
                    .arg(&bin)
                    .args(["--profile", "web", "--port", "3081", "--no-open"])
                    .current_dir(&core)
                    .creation_flags(0x08000000)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap();
                let pid = child.id();
                hosted = Some(child);
                pid
            } else {
                let parent = "const c=require('child_process').spawn(process.argv[1],[process.argv[2],'--profile','web','--port','3081','--no-open'],{cwd:process.argv[3],detached:true,stdio:'ignore'});require('fs').writeFileSync(process.argv[4],String(c.pid));c.unref()";
                let output = Command::new("node.exe")
                    .args(["-e", parent])
                    .arg(&shim)
                    .arg(&bin)
                    .arg(&core)
                    .arg(&shim_pid_file)
                    .creation_flags(0x08000000)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "temporary parent must exit cleanly"
                );
                fs::read_to_string(&shim_pid_file)
                    .unwrap()
                    .parse::<u32>()
                    .unwrap()
            };
            let mut retain = |pid| {
                // nosemgrep
                let handle = unsafe {
                    OpenProcess(
                        PROCESS_QUERY_LIMITED_INFORMATION
                            | PROCESS_SYNCHRONIZE
                            | PROCESS_TERMINATE,
                        0,
                        pid,
                    )
                };
                assert!(!handle.is_null(), "retain fixture {pid}");
                // nosemgrep
                handles.push((pid, unsafe { OwnedHandle::from_raw_handle(handle) }));
            };
            retain(shim_pid);
            let ready = core.join("ready.json");
            let started = std::time::Instant::now();
            while !ready.exists() && started.elapsed() < std::time::Duration::from_secs(10) {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            let ready: serde_json::Value = serde_json::from_slice(
                &fs::read(&ready).expect("temporary shim service ready"),
            )
            .unwrap();
            let listener = ready["pid"].as_u64().unwrap() as u32;
            let port = ready["port"].as_u64().unwrap() as u16;
            retain(
                fs::read_to_string(core.join("relay.pid"))
                    .unwrap()
                    .parse::<u32>()
                    .unwrap(),
            );
            retain(listener);
            retain(ready["mcp"].as_u64().unwrap() as u32);
            let snapshot = windows_process_snapshot(Some(listener), None).unwrap();
            let selected = orphan_harness_pids(&snapshot, bin.to_str().unwrap(), None);
            assert!(
                fs::rename(&core, case.join("renamed")).is_err(),
                "{mode}: fixture must pin core"
            );
            if mode == "hosted" {
                assert_eq!(selected, vec![]);
                assert!(!reclaim_orphan_port(&test_ctx(), &bin, port).unwrap());
                terminate_stale_harness_processes_at(&bin).unwrap();
                for (pid, handle) in &handles {
                    assert_eq!(
                        // nosemgrep
                        unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) },
                        WAIT_TIMEOUT,
                        "hosted fixture {pid} must survive"
                    );
                }
                assert!(fs::rename(&core, case.join("renamed")).is_err());
            } else {
                assert_eq!(
                    selected.len(),
                    1,
                    "{mode}: shim={shim_pid}, listener={listener}, snapshot={}",
                    String::from_utf8_lossy(&snapshot)
                );
                assert_eq!(
                    selected[0].0, shim_pid,
                    "{mode}: select the top shim, not just the listener"
                );
                assert_ne!(selected[0].1, 0);
                if mode == "port" {
                    assert!(reclaim_orphan_port(&test_ctx(), &bin, port).unwrap());
                } else {
                    terminate_stale_harness_processes_at(&bin).unwrap();
                }
                for (pid, handle) in &handles {
                    assert_eq!(
                        // nosemgrep
                        unsafe { WaitForSingleObject(handle.as_raw_handle(), 5000) },
                        WAIT_OBJECT_0,
                        "{mode}: fixture {pid} must exit"
                    );
                }
                assert!(!super::super::utils::is_port_in_use(port));
                fs::rename(&core, case.join("renamed"))
                    .expect("orphan shim must release core for rename");
            }
        }));
        for (pid, handle) in &handles {
            terminate_windows_process(*pid, handle.as_raw_handle(), kill_pid_tree)
                .expect("cleanup retained fixture only");
        }
        if let Some(mut child) = hosted {
            let _ = child.wait();
        }
        if let Err(error) = checked {
            std::panic::resume_unwind(error);
        }
    }
}

#[cfg(windows)]
#[test]
fn live_peer_service_is_not_reaped_from_temporary_core_directory() {
    use std::os::windows::process::CommandExt;

    // nosemgrep
    let root = std::env::temp_dir().join(format!(
        "dsh-sweep-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let core = root.join("dependencies").join("dsh");
    let bin = core
        .join("node_modules")
        .join("@deepseek-ai")
        .join("dsh")
        .join("lib")
        .join("bin.js");
    std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
    let ready = root.join("ready");
    std::fs::write(&bin, format!("require('net').createServer().listen(0, '127.0.0.1', function() {{ require('fs').writeFileSync({:?}, String(this.address().port)) }}); setTimeout(() => process.exit(0), 60000)", ready.to_string_lossy())).unwrap();
    let mut child = Command::new("node.exe")
        .arg(&bin)
        .args(["--profile", "web", "--port", "3081", "--no-open"])
        .current_dir(&core)
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn temporary service");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let started = std::time::Instant::now();
        while !ready.exists() && started.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(ready.exists(), "temporary service must become ready");
        assert!(
            std::fs::rename(&core, root.join("renamed")).is_err(),
            "a live service working directory must block Windows rename"
        );
        let port = std::fs::read_to_string(&ready)
            .unwrap()
            .parse::<u16>()
            .unwrap();
        assert!(!reclaim_orphan_port(&test_ctx(), &bin, port)
                .expect("live peer port must be preserved"));
        terminate_stale_harness_processes_at(&bin).expect("temporary core sweep");
        assert!(
            child.try_wait().unwrap().is_none(),
            "live peer desktop child must not be killed"
        );
        assert!(
            std::fs::rename(&core, root.join("renamed")).is_err(),
            "live peer must still pin its core directory"
        );
    }));
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&root);
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

#[cfg(windows)]
#[test]
fn orphan_service_releases_temporary_core_directory_for_rename() {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    // nosemgrep
    let root = std::env::temp_dir().join(format!(
        "dsh-孤儿-sweep-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let core = root.join("dependencies").join("dsh");
    let bin = core
        .join("node_modules")
        .join("@deepseek-ai")
        .join("dsh")
        .join("lib")
        .join("bin.js");
    std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
    let ready = root.join("ready");
    std::fs::write(&bin, format!("require('net').createServer().listen(0, '127.0.0.1', function() {{ require('fs').writeFileSync({:?}, String(this.address().port)) }}); setTimeout(() => process.exit(0), 60000)", ready.to_string_lossy())).unwrap();
    let pid_file = root.join("orphan.pid");
    let parent = "const {spawn}=require('child_process'); const c=spawn(process.execPath,[process.argv[1],'--profile','web','--port','3081','--no-open'],{cwd:process.argv[2],detached:true,stdio:'ignore'}); try { require('fs').writeFileSync(process.argv[3],String(c.pid)) } catch (error) { c.kill(); throw error } c.unref()";
    let result = std::panic::catch_unwind(|| {
        let output = Command::new("node.exe")
            .args(["-e", parent])
            .arg(&bin)
            .arg(&core)
            .arg(&pid_file)
            .creation_flags(0x08000000)
            .output()
            .expect("spawn temporary parent");
        assert!(
            output.status.success(),
            "temporary parent should spawn orphan"
        );
        let pid = std::fs::read_to_string(&pid_file)
            .expect("orphan pid file")
            .parse::<u32>()
            .expect("orphan pid");
        // nosemgrep
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        assert!(
            !handle.is_null(),
            "retain the temporary orphan process handle"
        );
        let check = std::panic::catch_unwind(|| {
            let started = std::time::Instant::now();
            while !ready.exists() && started.elapsed() < std::time::Duration::from_secs(5) {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            assert!(ready.exists(), "temporary orphan must become ready");
            assert!(
                std::fs::rename(&core, root.join("renamed")).is_err(),
                "orphan working directory must block Windows rename"
            );
            let port = std::fs::read_to_string(&ready)
                .unwrap()
                .parse::<u16>()
                .unwrap();
            assert!(super::super::utils::is_port_in_use(port));
            assert!(
                reclaim_orphan_port(&test_ctx(), &bin, port)
                    .expect("reclaim temporary orphan listener")
            );
            assert!(!super::super::utils::is_port_in_use(port));
            assert_eq!(
                // nosemgrep
                unsafe { WaitForSingleObject(handle, 5000) },
                WAIT_OBJECT_0,
                "the matching orphan should be terminated"
            );
            std::fs::rename(&core, root.join("renamed"))
                .expect("rename should succeed after orphan cleanup");
        });
        // nosemgrep
        if unsafe { WaitForSingleObject(handle, 0) } != WAIT_OBJECT_0 {
            kill_pid_tree(pid);
        }
        // nosemgrep
        unsafe { CloseHandle(handle) };
        if let Err(error) = check {
            std::panic::resume_unwind(error);
        }
    });
    if result.is_err()
        && let Ok(pid) = std::fs::read_to_string(&pid_file).and_then(|text| {
            text.parse::<u32>()
                .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
        })
    {
        let script =
            format!("(Get-CimInstance Win32_Process -Filter 'ProcessId = {pid}').CommandLine");
        if let Ok(output) = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .creation_flags(0x08000000)
            .output()
            && is_windows_harness_command_line(
                &String::from_utf8_lossy(&output.stdout),
                &bin.to_string_lossy(),
            )
        {
            kill_pid_tree(pid);
        }
    }
    let _ = std::fs::remove_dir_all(&root);
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

#[cfg(windows)]
#[test]
fn failed_taskkill_escalates_only_the_retained_process_handle() {
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    let mut child = Command::new("node.exe")
        .args(["-e", "setTimeout(() => {}, 60000)"])
        .creation_flags(0x08000000)
        .spawn()
        .unwrap();
    let result = terminate_windows_process(child.id(), child.as_raw_handle(), |_| {});
    let stopped = child.try_wait().unwrap().is_some();
    let _ = child.kill();
    let exit = child.wait().unwrap();
    result.expect("failed taskkill must fall back to retained handle");
    assert!(stopped, "fallback must confirm exit before returning");
    assert!(!exit.success());
    assert!(
        terminate_windows_process(0, std::ptr::null_mut(), |_| panic!(
            "invalid handle must not invoke taskkill"
        ))
        .unwrap_err()
        .starts_with("HARNESS_CLEANUP_FAILED:")
    );
}

#[cfg(windows)]
#[test]
fn terminating_process_is_not_reported_as_a_cleanup_failure() {
    use std::io::Write;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};

    let mut child = Command::new("node.exe")
        .args([
            "-e",
            "require('fs').readSync(0,Buffer.alloc(1),0,1,null);setTimeout(()=>process.exit(0),9000)",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x08000000)
        .spawn()
        .unwrap();
    // nosemgrep
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, child.id()) };
    assert!(!handle.is_null());
    // nosemgrep
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let result = terminate_windows_process(child.id(), handle.as_raw_handle(), |_| {
        child.stdin.take().unwrap().write_all(b"x").unwrap();
    });
    let stopped = child.try_wait().unwrap().is_some();
    let exit = child.wait().unwrap();
    result.expect("a process already terminating must be awaited, not reported as a cleanup failure");
    assert!(stopped, "cleanup must confirm exit before returning");
    assert!(exit.success());
}

#[cfg(windows)]
#[test]
fn denied_termination_waits_for_the_retained_process_to_exit() {
    use std::io::Write;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};

    let mut child = Command::new("node.exe")
        .args([
            "-e",
            "require('fs').readSync(0,Buffer.alloc(1),0,1,null);setTimeout(()=>process.exit(0),1500)",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x08000000)
        .spawn()
        .unwrap();
    // nosemgrep
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, child.id()) };
    assert!(!handle.is_null());
    // nosemgrep
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let result = terminate_windows_process(child.id(), handle.as_raw_handle(), |_| {
        child.stdin.take().unwrap().write_all(b"x").unwrap();
    });
    let stopped = child.try_wait().unwrap().is_some();
    let exit = child.wait().unwrap();
    result.expect("cleanup must confirm exit after a denied termination request");
    assert!(
        stopped,
        "cleanup must wait for the retained process to exit"
    );
    assert!(exit.success());
}

#[cfg(windows)]
#[test]
fn denied_handle_termination_reports_failure_and_preserves_process() {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
    let mut child = Command::new("node.exe")
        .args(["-e", "setTimeout(() => {}, 60000)"])
        .creation_flags(0x08000000)
        .spawn()
        .unwrap();
    // nosemgrep
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, child.id()) };
    assert!(!handle.is_null());
    let result = terminate_windows_process(child.id(), handle, |_| {});
    let alive = child.try_wait().unwrap().is_none();
    // nosemgrep
    unsafe { CloseHandle(handle) };
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        result
            .unwrap_err()
            .starts_with("HARNESS_CLEANUP_FAILED: cannot terminate process")
    );
    assert!(alive);
}

#[cfg(windows)]
#[test]
fn native_command_line_rejects_truncated_or_invalid_utf16() {
    let header = std::mem::size_of::<WindowsCommandLine>();
    let command: Vec<_> = r#"node.exe "path with spaces" "payload --no-open""#
        .encode_utf16()
        .collect();
    let bytes = header + (command.len() + 1) * 2;
    let mut buffer = vec![0usize; bytes.div_ceil(std::mem::size_of::<usize>())];
    // nosemgrep
    let string = unsafe { buffer.as_mut_ptr().cast::<u8>().add(header).cast::<u16>() };
    let valid = WindowsCommandLine {
        length: (command.len() * 2) as u16,
        maximum_length: ((command.len() + 1) * 2) as u16,
        buffer: string,
    };
    // nosemgrep
    unsafe {
        std::ptr::copy_nonoverlapping(command.as_ptr(), string, command.len());
        buffer
            .as_mut_ptr()
            .cast::<WindowsCommandLine>()
            .write(valid);
    }
    assert_eq!(
        decode_windows_command_line(&buffer, bytes).as_deref(),
        Some(r#"node.exe "path with spaces" "payload --no-open""#)
    );
    assert!(decode_windows_command_line(&buffer, header - 1).is_none());
    assert!(decode_windows_command_line(&buffer, bytes - 1).is_none());
    assert!(
        decode_windows_command_line(&buffer, std::mem::size_of_val(buffer.as_slice()) + 1)
            .is_none()
    );
    for invalid in [
        WindowsCommandLine {
            length: valid.length - 1,
            ..valid
        },
        WindowsCommandLine {
            maximum_length: valid.length - 2,
            ..valid
        },
        WindowsCommandLine {
            buffer: std::ptr::null(),
            ..valid
        },
        WindowsCommandLine {
            buffer: buffer.as_ptr().cast(),
            ..valid
        },
        WindowsCommandLine {
            buffer: usize::MAX as *const u16,
            ..valid
        },
    ] {
        // nosemgrep
        unsafe {
            buffer
                .as_mut_ptr()
                .cast::<WindowsCommandLine>()
                .write(invalid)
        };
        assert!(decode_windows_command_line(&buffer, bytes).is_none());
    }
    // nosemgrep
    unsafe {
        buffer
            .as_mut_ptr()
            .cast::<WindowsCommandLine>()
            .write(valid);
        string.write(0xd800);
    }
    assert!(decode_windows_command_line(&buffer, bytes).is_none());
    // nosemgrep
    unsafe { string.write(0) };
    assert!(decode_windows_command_line(&buffer, bytes).is_none());
}

#[cfg(windows)]
#[test]
fn native_process_snapshot_preserves_raw_command_line_and_filetime() {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetProcessTimes;

    let root = tempfile::Builder::new()
        .prefix("process-snapshot 空格-")
        .tempdir()
        .unwrap();
    let raw = format!(
        r#""{}" "payload --no-open" "escaped\"quote" --no-open"#,
        root.path().join("quoted path").join("entry.js").display()
    );
    let mut child = Command::new("node.exe")
        .args(["-e", "process.stdin.resume()", "--"])
        .raw_arg(&raw)
        .current_dir(root.path())
        .creation_flags(0x08000000)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn isolated snapshot probe");
    let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // nosemgrep
        let mut creation: FILETIME = unsafe { std::mem::zeroed() };
        let mut exit = creation;
        let mut kernel = creation;
        let mut user = creation;
        assert_ne!(
            // nosemgrep
            unsafe {
                GetProcessTimes(
                    child.as_raw_handle(),
                    &mut creation,
                    &mut exit,
                    &mut kernel,
                    &mut user,
                )
            },
            0
        );
        let expected =
            u64::from(creation.dwHighDateTime) << 32 | u64::from(creation.dwLowDateTime);
        let started = std::time::Instant::now();
        let output = windows_process_snapshot(Some(child.id()), None).unwrap();
        eprintln!("native target snapshot: {:?}", started.elapsed());
        let entries = String::from_utf8(output).unwrap();
        let entries: Vec<WindowsProcessEntry> = entries
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.pid, child.id());
        assert_eq!(
            entry.created, expected,
            "creation time must retain 100 ns precision"
        );
        assert!(
            entry.command_line.ends_with(&raw),
            "raw quoting must survive: {}",
            entry.command_line
        );
        assert_eq!(entry.ancestors[0].pid, std::process::id());
        assert_ne!(entry.ancestors[0].created, 0);
        assert!(!entry.ancestors_truncated || entry.ancestors.len() == 8);
        let started = std::time::Instant::now();
        let output = windows_process_snapshot(None, None).unwrap();
        eprintln!("native full snapshot: {:?}", started.elapsed());
        let entries = String::from_utf8(output).unwrap();
        let entry = entries
            .lines()
            .map(|line| serde_json::from_str::<WindowsProcessEntry>(line).unwrap())
            .find(|entry| entry.pid == child.id())
            .expect("full snapshot must retain the controlled probe");
        assert_eq!(entry.created, expected);
        assert!(entry.command_line.ends_with(&raw));

        let source = include_str!("win_process_snapshot.rs");
        let snapshot = source
            .split("pub fn windows_process_snapshot(")
            .nth(1)
            .unwrap();
        assert!(
            !snapshot.contains("Command::new("),
            "process snapshots must not spawn an interpreter"
        );
    }));
    drop(child.stdin.take());
    let exited = child.wait().expect("wait for isolated snapshot probe");
    if let Err(error) = checked {
        std::panic::resume_unwind(error);
    }
    assert!(exited.success());
}

#[cfg(windows)]
#[test]
fn orphan_decision_treats_exiting_process_as_terminated() {
    assert_eq!(
        confirm_orphan_decision(true, 7, 7),
        OrphanDecision::Terminate
    );
    assert_eq!(
        confirm_orphan_decision(false, 7, 7),
        OrphanDecision::AlreadyExited
    );
    assert_eq!(
        confirm_orphan_decision(true, 7, 8),
        OrphanDecision::Mismatch
    );
    assert_eq!(
        confirm_orphan_decision(false, 7, 8),
        OrphanDecision::Mismatch
    );
    assert_eq!(
        confirm_orphan_decision(true, 0, 0),
        OrphanDecision::Mismatch
    );
    assert_eq!(
        confirm_orphan_decision(false, 0, 0),
        OrphanDecision::Mismatch
    );
}

#[cfg(windows)]
#[test]
fn creation_mismatch_preserves_the_live_process() {
    use std::os::windows::process::CommandExt;
    let mut child = Command::new("node.exe")
        .args(["-e", "setTimeout(() => {}, 60000)"])
        .creation_flags(0x08000000)
        .spawn()
        .unwrap();
    let result = terminate_confirmed_process(child.id(), 1);
    let snapshot = windows_process_snapshot(Some(child.id()), None).unwrap();
    let entry: WindowsProcessEntry = serde_json::from_slice(&snapshot).unwrap();
    let sub_microsecond = entry.created / 10 * 10 + (entry.created + 1) % 10;
    let precise_result = terminate_confirmed_process(child.id(), sub_microsecond);
    let alive = child.try_wait().unwrap().is_none();
    let _ = child.kill();
    let _ = child.wait();
    assert!(!result.unwrap());
    assert!(!precise_result.unwrap());
    assert!(
        alive,
        "PID creation time mismatch must preserve the process"
    );
}

#[cfg(windows)]
#[test]
fn path_within_matches_core_dir_on_component_boundary() {
    let core = r"C:\Users\u\AppData\Roaming\dsh-tauri\dependencies\dsh";
    assert!(path_within(core, core));
    assert!(path_within(&format!(r"{core}\"), core));
    assert!(path_within(
        &format!(r"\\?\{}\node_modules\x.node", core.to_uppercase()),
        core
    ));
    assert!(!path_within(&format!("{core}-0.2.1-rc.3-1"), core));
    assert!(!path_within(r"C:\Users\u\other", core));
}

#[cfg(windows)]
#[test]
fn core_holder_without_entry_cmdline_resolves_to_orphan_relay_root() {
    let bin = r"C:\x\dependencies\dsh\node_modules\@deepseek-ai\dsh\lib\bin.js";
    let shim = format!(r#""C:\nvmd\bin\node.exe" "{bin}" --profile web --port 3080 --no-open"#);
    let relay = format!(r#"cmd.exe /C node "{bin}" --profile web --port 3080 --no-open"#);
    let line = |holds: bool| {
        serde_json::json!({
            "pid": 10, "created": 100, "commandLine": "node.exe runner.js", "holdsCore": holds,
            "ancestors": [
                { "pid": 20, "created": 90, "name": "node.exe", "commandLine": "node.exe real-host.js" },
                { "pid": 30, "created": 50, "name": "cmd.exe", "commandLine": relay },
                { "pid": 40, "created": 40, "name": "node.exe", "commandLine": shim },
            ],
        })
        .to_string()
    };
    assert_eq!(
        orphan_harness_pids(line(true).as_bytes(), bin, None),
        vec![(40, 40)]
    );
    assert_eq!(
        orphan_harness_pids(line(false).as_bytes(), bin, None),
        vec![]
    );
    assert_eq!(
        orphan_harness_pids(line(true).as_bytes(), bin, Some(40)),
        vec![]
    );
}

#[cfg(windows)]
#[test]
fn orphan_selection_excludes_owned_foreign_and_plugin_processes() {
    let bin = r"C:\sandbox\dev\dependencies\dsh\node_modules\@deepseek-ai\dsh\lib\bin.js";
    let lines = [
        serde_json::json!({ "pid": 101, "created": 1001, "commandLine": format!("node.exe {bin} --profile web --port 3081 --no-open"), "ancestors": [] }),
        serde_json::json!({ "pid": 102, "created": 1002, "commandLine": format!("node.exe {bin} --profile web --port 3082 --no-open"), "ancestors": [] }),
        serde_json::json!({ "pid": 103, "created": 1003, "commandLine": format!("node.exe {bin} plugin --profile web --port 3083"), "ancestors": [] }),
        serde_json::json!({ "pid": 104, "created": 1004, "commandLine": format!("node.exe {bin}.backup --profile web --port 3084"), "ancestors": [] }),
    ];
    let output = lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(
        orphan_harness_pids(output.as_bytes(), bin, Some(102)),
        vec![(101, 1001)]
    );
    assert_eq!(
        orphan_harness_pids(b"invalid json", bin, None),
        Vec::<(u32, u64)>::new()
    );
}

#[cfg(windows)]
#[test]
fn orphan_selection_sweeps_through_relay_ancestors() {
    let bin = r"C:\Users\Example User\AppData\Roaming\dsh-tauri\dependencies\dsh\node_modules\@deepseek-ai\dsh\lib\bin.js";
    let service = format!(r#"node.exe "{bin}" --profile web --port 3080 --no-open"#);
    let relay = format!(r#""cmd.exe" /C node "{bin}" --profile web --port 3080 --no-open"#);
    let shim = format!(r#""C:\nvmd\bin\node.exe" "{bin}" --profile web --port 3080 --no-open"#);
    let entry = |pid: u32, ancestors: Vec<serde_json::Value>| serde_json::json!({ "pid": pid, "created": 1000 + u64::from(pid), "commandLine": service, "ancestors": ancestors });
    let ancestor = |created: u64, pid: u32, name: &str, command_line: &str| serde_json::json!({ "pid": pid, "created": created, "name": name, "commandLine": command_line });
    let output = [
        // 垫片退出，只剩 `cmd.exe` 压着真身 → 须连转发层一起结束
        entry(201, vec![ancestor(1100, 301, "cmd.exe", &relay)]),
        entry(
            202,
            vec![
                ancestor(1102, 302, "cmd.exe", &relay),
                ancestor(1101, 402, "node.exe", &shim),
            ],
        ),
        entry(
            211,
            vec![
                ancestor(1112, 311, "cmd.exe", &relay),
                ancestor(1111, 411, "node.exe", &shim),
                ancestor(1110, 511, "deepseek-harness-desktop.exe", ""),
            ],
        ),
        // 真身直接挂在桌面实例下（没有垫片）→ 实例仍持有，不能碰
        entry(
            203,
            vec![ancestor(1103, 403, "deepseek-harness-desktop.exe", "")],
        ),
        // 命令行里出现 `--no-open` 但不是转发层（用户自己的 shell）→ 不能碰
        entry(
            204,
            vec![ancestor(
                1104,
                304,
                "powershell.exe",
                &format!("pwsh -Command \"{service}\""),
            )],
        ),
        // 祖先创建时间晚于后代：父子关系已失效（PID 复用），退回按子进程本身清扫
        entry(205, vec![ancestor(9999, 305, "cmd.exe", &relay)]),
        // 用户自己开着 `cmd.exe /K` 交互 shell 跑同一个入口 → 那是服务的宿主，不能碰
        entry(
            206,
            vec![ancestor(
                1106,
                306,
                "cmd.exe",
                &relay.replace("/C node", "/K node"),
            )],
        ),
        entry(208, vec![ancestor(1108, 308, "cmd.exe", &format!("{relay} & echo retained"))]),
        entry(209, vec![ancestor(1109, 309, "cmd.exe", &relay.replace(bin, r"C:\foreign\bin.js"))]),
        entry(210, vec![ancestor(0, 310, "cmd.exe", &relay)]),
        // 祖先链被层数上限截断：上方仍可能有持有者，不能清扫
        serde_json::json!({ "pid": 207, "created": 1207, "commandLine": service, "ancestors": [ancestor(1107, 307, "cmd.exe", &relay)], "ancestorsTruncated": true }),
    ]
    .iter()
    .map(ToString::to_string)
    .collect::<Vec<_>>()
    .join("\n");
    assert_eq!(
        orphan_harness_pids(output.as_bytes(), bin, None),
        vec![(301, 1100), (402, 1101), (205, 1205)]
    );
    assert_eq!(
        orphan_harness_pids(output.as_bytes(), bin, Some(301)),
        vec![(402, 1101), (205, 1205)]
    );
}

#[cfg(windows)]
#[test]
fn orphan_selection_requires_a_complete_same_command_shim_chain() {
    let bin = r"C:\sandbox\dependencies\dsh\lib\bin.js";
    let service = format!(r#"node.exe "{bin}" --profile web --port 3080 --no-open"#);
    let relay = format!(r#"cmd.exe /C {service}"#);
    let shim = format!(r#""C:\nvmd\bin\node.exe" "{bin}" --profile web --port 3080 --no-open"#);
    let chain = serde_json::json!({
        "pid": 101, "created": 1003, "commandLine": service,
        "ancestors": [
            { "pid": 102, "created": 1002, "name": "cmd.exe", "commandLine": relay },
            { "pid": 103, "created": 1001, "name": "node.exe", "commandLine": shim }
        ]
    });
    let select = |entry: &serde_json::Value, owned| {
        orphan_harness_pids(entry.to_string().as_bytes(), bin, owned)
    };
    assert_eq!(select(&chain, None), vec![(103, 1001)]);
    for owned in [101, 102, 103] {
        assert_eq!(select(&chain, Some(owned)), vec![], "owned {owned}");
    }
    for (pointer, value) in [
        ("/created", serde_json::json!(0)),
        ("/ancestorsTruncated", serde_json::json!(true)),
        ("/ancestors/0/created", serde_json::json!(0)),
        ("/ancestors/1/created", serde_json::json!(0)),
        ("/ancestors/1/pid", serde_json::json!(101)),
        ("/ancestors/1/name", serde_json::json!("notnode.exe")),
        ("/ancestors/1/commandLine", serde_json::Value::Null),
        (
            "/ancestors/1/commandLine",
            serde_json::json!(shim.replace(bin, r"C:\foreign\bin.js")),
        ),
        (
            "/ancestors/1/commandLine",
            serde_json::json!(shim.replace("3080", "3081")),
        ),
        (
            "/ancestors/1/commandLine",
            serde_json::json!(shim.replace("web", "other")),
        ),
        (
            "/ancestors/1/commandLine",
            serde_json::json!(shim.replace(" --no-open", "")),
        ),
        (
            "/ancestors/1/commandLine",
            serde_json::json!(shim.replace(" --profile", " plugin --profile")),
        ),
        (
            "/ancestors/0/commandLine",
            serde_json::json!(relay.replace("/C", "/K")),
        ),
        (
            "/ancestors/0/commandLine",
            serde_json::json!(format!("{relay} & echo retained")),
        ),
        (
            "/ancestors/0/commandLine",
            serde_json::json!(relay.replace("3080", "3081")),
        ),
    ] {
        let mut invalid = chain.clone();
        if pointer == "/ancestorsTruncated" {
            invalid["ancestorsTruncated"] = value;
        } else {
            *invalid.pointer_mut(pointer).unwrap() = value;
        }
        assert_eq!(select(&invalid, None), vec![], "{pointer}: {invalid}");
    }
    let mut direct_node = chain.clone();
    direct_node["ancestors"].as_array_mut().unwrap().remove(0);
    assert_eq!(select(&direct_node, None), vec![]);
    for (name, command) in [
        ("deepseek-harness-desktop.exe", "desktop.exe".to_string()),
        ("cmd.exe", format!("cmd.exe /K {service}")),
        ("node.exe", service.clone()),
    ] {
        let mut hosted = chain.clone();
        hosted["ancestors"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "pid": 104, "created": 1000, "name": name, "commandLine": command
            }));
        assert_eq!(select(&hosted, None), vec![], "{name}");
    }
    let flags = r#"--max-old-space-size=8192 --report-directory="C:\用户 data\logs""#;
    let patch = r#"--patch "C:\用户 data\cordis.patch.yml" "#;
    let mut options = chain.clone();
    options["commandLine"] = serde_json::json!(
        service
            .replace("node.exe ", &format!("node.exe {flags} "))
            .replace("--port", &format!("{patch}--port"))
    );
    options["ancestors"][0]["commandLine"] = serde_json::json!(
        relay
            .replace("node.exe ", &format!("node.exe {flags} "))
            .replace("--port", &format!("{patch}--port"))
    );
    options["ancestors"][1]["commandLine"] = serde_json::json!(
        shim.replace(r#"node.exe" "#, &format!(r#"node.exe" {flags} "#))
            .replace("--port", &format!("{patch}--port"))
    );
    assert_eq!(select(&options, None), vec![(103, 1001)]);
    options["ancestors"][1]["commandLine"] = serde_json::json!(
        options["ancestors"][1]["commandLine"]
            .as_str()
            .unwrap()
            .replace("8192", "4096")
    );
    assert_eq!(select(&options, None), vec![]);
    let mut reused_shim = chain.clone();
    reused_shim["ancestors"][1]["created"] = serde_json::json!(1004);
    assert_eq!(select(&reused_shim, None), vec![(102, 1002)]);
    let mut nested = chain.clone();
    nested["ancestors"].as_array_mut().unwrap().extend([
        serde_json::json!({ "pid": 104, "created": 1000, "name": "cmd.exe", "commandLine": relay }),
        serde_json::json!({ "pid": 105, "created": 999, "name": "node.exe", "commandLine": shim }),
    ]);
    assert_eq!(select(&nested, None), vec![(105, 999)]);
    let duplicate = format!("{chain}\n{chain}");
    assert_eq!(
        orphan_harness_pids(duplicate.as_bytes(), bin, None),
        vec![(103, 1001)]
    );
}

#[cfg(windows)]
#[test]
fn windows_harness_command_line_rejects_impostor_executable_and_embedded_flags() {
    let bin = r"C:\sandbox\dependencies\dsh\lib\bin.js";
    for command in [
        format!(r#"notnode.exe "{bin}" --profile web --port 3081 --no-open"#),
        format!(r#"node.exe "{bin}" --profile web --port 3081 "payload --no-open""#),
        format!(r#"node.exe "{bin}" --profile web --port 3081 --no-open extra.js"#),
    ] {
        assert!(!is_windows_harness_command_line(&command, bin), "{command}");
    }
}

#[cfg(windows)]
#[test]
fn windows_harness_command_line_matches_only_the_active_core_service() {
    let carrier = crate::service::profile::carrier_node_args(true);
    let bin = r"C:\sandbox\dsh\lib\bin.js";
    let command = format!(
        r#"node.exe {} "{}" "{bin}" --profile desktop --patch "C:\data path\patch.yml" --port 3080 --no-open"#,
        carrier[0].to_string_lossy(),
        carrier[1].to_string_lossy()
    );
    assert!(is_windows_harness_command_line(&command, bin));
    let arguments = windows_harness_arguments(&command, bin).unwrap();
    assert_eq!(arguments[0], carrier[0].to_string_lossy());
    assert!(is_windows_harness_command_line(
        &command.replace("3080", "3081"),
        bin
    ));
    assert!(!is_windows_harness_command_line(
        &command.replace("--profile desktop", "plugin --profile desktop"),
        bin
    ));
    let bin = r"C:\Users\Example User\AppData\Roaming\dsh-tauri\dev\dependencies\dsh\node_modules\@deepseek-ai\dsh\lib\bin.js";
    let command = format!(r#""C:\node.exe" "{bin}" --profile web --port 3081 --no-open"#);
    assert!(is_windows_harness_command_line(&command, bin));
    assert!(!is_windows_harness_command_line(
        &command.replace(&format!(r#""{bin}""#), bin),
        bin
    ));
    // 回归 issue #751：node 与入口之间夹着堆选项时仍须命中孤儿。
    assert!(is_windows_harness_command_line(
        &command.replace(
            r#""C:\node.exe" "#,
            r#""C:\node.exe" --max-old-space-size=8192 "#
        ),
        bin
    ));
    assert!(is_windows_harness_command_line(
        &format!(
            r#"node.exe --max-old-space-size=8192 "{bin}" --profile web --port 3081 --no-open"#
        ),
        bin
    ));
    for flags in [
        r#"--report-on-fatalerror "--report-directory=C:\用户 data\logs" --report-filename=fatal.json"#,
        r#"--report-on-fatalerror --report-directory="C:\用户 data\logs" --report-filename=fatal.json"#,
        r#"--max-old-space-size=8192 --report-on-fatalerror "--report-directory=C:\用户 data\logs" --report-filename=fatal.json"#,
    ] {
        assert!(is_windows_harness_command_line(
            &format!(r#"node.exe {flags} "{bin}" --profile web --port 3081 --no-open"#),
            bin
        ));
        assert!(!is_windows_harness_command_line(
            &format!(
                r#"node.exe unrelated.js {flags} "{bin}" --profile web --port 3081 --no-open"#
            ),
            bin
        ));
    }
    // 入口前还夹着别的脚本参数时不得命中，避免误伤外来的 node 进程。
    assert!(!is_windows_harness_command_line(
        &format!(
            r#"node.exe unrelated.js --max-old-space-size=8192 "{bin}" --profile web --port 3081 --no-open"#
        ),
        bin
    ));
    assert!(!is_windows_harness_command_line(
        &command.replace(bin, &format!("{bin}.backup")),
        bin
    ));
    assert!(!is_windows_harness_command_line(
        &command.replace(bin, &format!("{bin}-foreign")),
        bin
    ));
    assert!(!is_windows_harness_command_line(
        &command.replace(" --profile", " plugin --profile"),
        bin
    ));
    assert!(!is_windows_harness_command_line(
        "node.exe other.js --profile web --port 3081",
        bin
    ));
    assert!(!is_windows_harness_command_line(
        &format!(r#"node.exe unrelated.js "{bin}" --profile web --port 3081"#),
        bin
    ));
}

#[test]
fn harness_cmdline_matches_macos_app_data_path_with_spaces() {
    let bin = "/Users/simon/Library/Application Support/dsh-tauri/dependencies/dsh/node_modules/@deepseek-ai/dsh/lib/bin.js";
    let cmdline = format!("/opt/homebrew/bin/node {bin} --profile web --port 3084");
    assert!(is_harness_command_line(&cmdline, bin));
}

#[test]
fn harness_cmdline_rejects_foreign_and_prefix_paths() {
    let bin = "/home/u/.dsh/dependencies/dsh/node_modules/@deepseek-ai/dsh/lib/bin.js";
    // 用户其它 node 程序
    assert!(!is_harness_command_line(
        "node /usr/bin/some-server.js",
        bin
    ));
    // 路径前缀相似但不同（整词匹配，不做子串匹配）
    assert!(!is_harness_command_line(
        "node /home/u/.dsh/dependencies/dsh-extra/tool.js",
        bin
    ));
    // 完整路径只是另一参数的前缀时不能命中
    assert!(!is_harness_command_line(
        &format!("node {bin}.backup --profile web --port 3083"),
        bin
    ));
    // 同一 dsh 入口执行插件命令时不是 Harness 服务，不能清扫
    assert!(!is_harness_command_line(
        &format!("node {bin} plugin list"),
        bin
    ));
    // 即使插件转发了服务参数，也不能被清扫
    assert!(!is_harness_command_line(
        &format!("node {bin} plugin --profile web add --port 3083"),
        bin
    ));
    // 名为 plugin 的 profile 仍是合法的 Harness 服务
    assert!(is_harness_command_line(
        &format!("node {bin} --profile plugin --port 3083"),
        bin
    ));
    // 路径作为另一个参数的后缀时不能命中
    assert!(!is_harness_command_line(
        &format!("node prefix{bin} --profile web --port 3083"),
        bin
    ));
    // 空命令行
    assert!(!is_harness_command_line("", bin));
}

/// 回归：nvmd 等 Node 版本管理器的垫片以 `cmd.exe /C node <entry>` 转交真身，
/// 垫片先退出后真身仍占着端口。旧谓词要求「父进程已退出」才清扫，此时真身的父
/// 进程 `cmd.exe` 还活着 → 漏杀，端口一直占着，下次启动 EADDRINUSE。
/// 新谓词按入口路径清扫，并连带结束上方的转发层。
#[cfg(windows)]
#[test]
fn orphan_service_is_swept_through_live_relay_ancestors() {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    fn read_pid(path: &std::path::Path) -> u32 {
        std::fs::read_to_string(path)
            .expect("pid file")
            .trim()
            .parse::<u32>()
            .expect("pid")
    }

    // nosemgrep
    let root = std::env::temp_dir().join(format!(
        "dsh-转发链-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let core = root.join("dependencies").join("dsh");
    let bin = core
        .join("node_modules")
        .join("@deepseek-ai")
        .join("dsh")
        .join("lib")
        .join("bin.js");
    std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
    let ready = root.join("ready");
    let service_pid_file = root.join("service.pid");
    std::fs::write(
        &bin,
        format!(
            "require('fs').writeFileSync({:?}, String(process.pid)); require('fs').writeFileSync({:?}, 'ready'); setTimeout(() => process.exit(0), 60000)",
            service_pid_file.to_string_lossy(),
            ready.to_string_lossy()
        ),
    )
    .unwrap();
    let relay_pid_file = root.join("relay.pid");
    let relay = "const {spawn}=require('child_process'); const c=spawn('cmd.exe',['/C','node',process.argv[1],'--profile','web','--port','3081','--no-open'],{cwd:process.argv[2],detached:true,stdio:'ignore'}); require('fs').writeFileSync(process.argv[3],String(c.pid)); c.unref()";
    let result = std::panic::catch_unwind(|| {
        let output = Command::new("node.exe")
            .args(["-e", relay])
            .arg(&bin)
            .arg(&core)
            .arg(&relay_pid_file)
            .creation_flags(0x08000000)
            .output()
            .expect("spawn temporary relay");
        assert!(
            output.status.success(),
            "temporary relay should spawn the service through cmd.exe"
        );
        let relay_pid = read_pid(&relay_pid_file);
        let started = std::time::Instant::now();
        while !ready.exists() && started.elapsed() < std::time::Duration::from_secs(15) {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        if !ready.exists() {
            if let Ok(raw) = std::fs::read_to_string(&service_pid_file) {
                if let Ok(service_pid) = raw.trim().parse::<u32>() {
                    kill_pid_tree(service_pid);
                }
            }
            kill_pid_tree(relay_pid);
            panic!("temporary service must become ready");
        }
        let service = read_pid(&service_pid_file);
        // nosemgrep
        let service_handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, service) };
        assert!(!service_handle.is_null(), "retain the service handle");
        // nosemgrep
        let relay_handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, relay_pid) };
        assert!(!relay_handle.is_null(), "retain the relay handle");
        let check = std::panic::catch_unwind(|| {
            terminate_stale_harness_processes_at(&bin).expect("temporary core sweep");
            assert_eq!(
                // nosemgrep
                unsafe { WaitForSingleObject(service_handle, 5000) },
                WAIT_OBJECT_0,
                "the relayed orphan service should be terminated"
            );
            assert_eq!(
                // nosemgrep
                unsafe { WaitForSingleObject(relay_handle, 5000) },
                WAIT_OBJECT_0,
                "the live relay ancestors should be terminated with it"
            );
        });
        // nosemgrep
        if unsafe { WaitForSingleObject(service_handle, 0) } != WAIT_OBJECT_0 {
            kill_pid_tree(service);
        }
        // nosemgrep
        if unsafe { WaitForSingleObject(relay_handle, 0) } != WAIT_OBJECT_0 {
            kill_pid_tree(relay_pid);
        }
        // nosemgrep
        unsafe { CloseHandle(service_handle) };
        // nosemgrep
        unsafe { CloseHandle(relay_handle) };
        if let Err(error) = check {
            std::panic::resume_unwind(error);
        }
    });
    let _ = std::fs::remove_dir_all(&root);
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

/// 回归（issue #91）：Unix 上 `kill_pid_tree` 对「无独立进程组」的进程
/// 必须回退到直接杀 PID——否则手动 CLI 拉起的外围 dsh 永远杀不掉，
/// 残留进程持续占用端口导致端口一路递增。
#[cfg(unix)]
#[test]
fn kill_pid_tree_falls_back_to_direct_pid_kill() {
    // 子进程不设独立进程组（模拟手动拉起的外围 dsh）；2 秒后自然退出，
    // 若 kill_pid_tree 未能杀死它，wait 会等到 2 秒后自然退出 → 超时断言失败
    let mut child = Command::new("sh")
        .arg("-c")
        .arg("sleep 2")
        .spawn()
        .expect("spawn sleep child");
    let pid = child.id();
    // 给子进程一点时间进入 sleep，确保信号发到的是 sleep 而非刚 fork 的 sh
    std::thread::sleep(std::time::Duration::from_millis(200));
    let started = std::time::Instant::now();
    kill_pid_tree(pid);
    let status = child.wait().expect("wait for child");
    assert!(
        started.elapsed() < std::time::Duration::from_millis(1500),
        "child should have been killed by kill_pid_tree, not waited for natural exit"
    );
    // 被信号杀死：success() 为 false（SIGTERM 143 / SIGKILL 137）
    assert!(!status.success());
}

/// 正常路径：根进程在独立进程组中（与启动时 `process_group(0)` 对应），
/// 负 PID 组信号应能结束整个进程树。
#[cfg(unix)]
#[test]
fn kill_pid_tree_kills_process_group() {
    use std::os::unix::process::CommandExt;
    let mut child = Command::new("sh")
        .arg("-c")
        .arg("sleep 2")
        .process_group(0)
        .spawn()
        .expect("spawn group child");
    let pid = child.id();
    std::thread::sleep(std::time::Duration::from_millis(200));
    let started = std::time::Instant::now();
    kill_pid_tree(pid);
    let status = child.wait().expect("wait for group child");
    assert!(started.elapsed() < std::time::Duration::from_millis(1500));
    assert!(!status.success());
}
