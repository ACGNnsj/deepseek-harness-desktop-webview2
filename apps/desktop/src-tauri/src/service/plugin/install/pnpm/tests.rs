use super::*;

#[cfg(test)]
pub(super) mod tests {
    use super::super::super::super::process::TEST_PROCESS_LOCK;
    use super::super::*;

    #[tokio::test]
    async fn startup_pnpm_paths_reread_metadata_and_skip_unneeded_probes() {
        let app_services = AppServices::default();
        let _test_guard = TEST_PROCESS_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        let modules = profile.join("node_modules").join(".modules.yaml");
        let pnpm_root = root.path().join("pnpm");
        let manifest = pnpm_root.join("package.json");
        let binary = pnpm_root.join("bin").join("pnpm.cjs");
        let user = root.path().join("must-not-be-probed");
        let node = root.path().join("node");
        let bin_dir = root.path().join("desktop-bin");
        std::fs::create_dir_all(modules.parent().unwrap()).unwrap();
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        let yaml = "storeDir: /store/v10\n";
        std::fs::write(&modules, yaml).unwrap();
        std::fs::write(&manifest, r#"{"version":"11.2.0"}"#).unwrap();
        assert_eq!(read_modules_yaml_at(&profile).as_deref(), Some(yaml));
        assert_eq!(profile_store_major_at(&profile), Some(10));
        assert_eq!(
            profile_store_base_dir_at(&profile).as_deref(),
            Some("/store")
        );
        assert_eq!(bundled_pnpm_major_at(&pnpm_root), Some(11));

        let process_guard = acquire_process_lock(&app_services.plugin).await.unwrap();
        for present in [false, true] {
            if present {
                std::fs::write(&binary, "").unwrap();
            }
            let prefer = tokio::time::timeout(
                std::time::Duration::from_millis(100),
                harness_prefer_bundled_pnpm_from(&app_services.plugin, None, None,
                    &profile,
                    &pnpm_root,
                    &binary,
                    Some(&user),
                    &node,
                    &bin_dir,
                ),
            )
            .await
            .expect("missing or incompatible bundled pnpm must not acquire the probe lock")
            .unwrap();
            assert!(!prefer);
        }
        drop(process_guard);

        for store in [11, 10] {
            let json = format!(r#"{{"storeDir":"/store/v{store}"}}"#);
            std::fs::write(&modules, &json).unwrap();
            assert_eq!(profile_store_major_at(&profile), Some(store));
            assert_eq!(
                profile_store_base_dir_at(&profile).as_deref(),
                Some("/store")
            );
            assert_eq!(
                harness_prefer_bundled_pnpm_from(&app_services.plugin, None, None,
                    &profile, &pnpm_root, &binary, None, &node, &bin_dir,
                )
                .await
                .unwrap(),
                store == 11
            );
            assert_eq!(std::fs::read_to_string(&modules).unwrap(), json);
        }
        std::fs::write(&manifest, r#"{"version":"10.9.0"}"#).unwrap();
        assert_eq!(bundled_pnpm_major_at(&pnpm_root), Some(10));
        assert!(harness_prefer_bundled_pnpm_from(&app_services.plugin, None, None,
            &profile, &pnpm_root, &binary, None, &node, &bin_dir,
        )
        .await
        .unwrap());
    }

    /// `pnpm_version_cache` 以 (path, len, mtime) 为键复用 `--version` 主版本；
    /// 文件变化后缓存失效并重新探测（本测试用不可执行文件，探测降级为 None）。
    #[tokio::test]
    async fn pnpm_version_cache_hits_by_identity_and_invalidates_on_change() {
        let app_services = AppServices::default();
        let _test_guard = TEST_PROCESS_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        let pnpm_root = root.path().join("pnpm");
        let binary = pnpm_root.join("bin").join("pnpm.cjs");
        let user = root.path().join("must-not-be-probed");
        let node = root.path().join("node");
        let bin_dir = root.path().join("desktop-bin");
        std::fs::create_dir_all(profile.join("node_modules")).unwrap();
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(pnpm_root.join("package.json"), r#"{"version":"11.2.0"}"#).unwrap();
        std::fs::write(&binary, "").unwrap();
        std::fs::write(&user, "cached major 10").unwrap();
        let cache = std::sync::Mutex::new(None);
        let key = (
            dunce::canonicalize(&user).unwrap(),
            std::fs::metadata(&user).unwrap().len(),
            std::fs::metadata(&user).unwrap().modified().unwrap(),
        );
        *cache.lock().unwrap() = Some((key, Some(10)));

        // store 未知时用户 pnpm ≥ 10 → 不强制捆绑版（false）；命中缓存不会 spawn user。
        assert!(!harness_prefer_bundled_pnpm_from(&app_services.plugin,
            Some(&cache), None, &profile, &pnpm_root, &binary, Some(&user), &node, &bin_dir,
        )
        .await
        .unwrap());

        // 身份变化后缓存失效：重新探测不可执行文件降级为 None → 使用捆绑版（true）。
        std::fs::write(&user, "changed file identity after update").unwrap();
        assert!(harness_prefer_bundled_pnpm_from(&app_services.plugin,
            Some(&cache), None, &profile, &pnpm_root, &binary, Some(&user), &node, &bin_dir,
        )
        .await
        .unwrap());
        // 探测失败（None）不得写入缓存，下一次启动仍会重探。
        let changed_key = (
            dunce::canonicalize(&user).unwrap(),
            std::fs::metadata(&user).unwrap().len(),
            std::fs::metadata(&user).unwrap().modified().unwrap(),
        );
        assert!(
            cache
                .lock()
                .unwrap()
                .as_ref()
                .is_none_or(|(cached_key, _)| cached_key != &changed_key)
        );
    }

    /// 全新进程（内存缓存为空）也能命中 `$DSH_HOME/pnpm-version-cache.json`；
    /// 用户 pnpm 文件身份变化后磁盘缓存失效，旧条目不得被 None 覆盖。
    #[tokio::test]
    async fn pnpm_version_disk_cache_hits_fresh_process_and_invalidates_on_change() {
        let app_services = AppServices::default();
        let _test_guard = TEST_PROCESS_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        let pnpm_root = root.path().join("pnpm");
        let binary = pnpm_root.join("bin").join("pnpm.cjs");
        let user = root.path().join("must-not-be-probed");
        let cache_file = root.path().join("pnpm-version-cache.json");
        let node = root.path().join("node");
        let bin_dir = root.path().join("desktop-bin");
        std::fs::create_dir_all(profile.join("node_modules")).unwrap();
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(pnpm_root.join("package.json"), r#"{"version":"11.2.0"}"#).unwrap();
        std::fs::write(&binary, "").unwrap();
        std::fs::write(&user, "disk cached major 10").unwrap();
        let old_key = (
            dunce::canonicalize(&user).unwrap(),
            std::fs::metadata(&user).unwrap().len(),
            std::fs::metadata(&user).unwrap().modified().unwrap(),
        );
        version_cache::write_disk_cache_for(&cache_file, &old_key, 10).unwrap();

        // 内存缓存为空（模拟冷启动），磁盘命中 10 → 用户版 ≥ 10，不强制捆绑（false）。
        assert!(!harness_prefer_bundled_pnpm_from(&app_services.plugin,
            None, Some(&cache_file), &profile, &pnpm_root, &binary,
            Some(&user), &node, &bin_dir,
        )
        .await
        .unwrap());

        // 文件身份变化 → 磁盘缓存失效；不可执行文件探测降级 None → 使用捆绑版（false→true）。
        std::fs::write(&user, "changed identity invalidates disk entry").unwrap();
        assert!(harness_prefer_bundled_pnpm_from(&app_services.plugin,
            None, Some(&cache_file), &profile, &pnpm_root, &binary,
            Some(&user), &node, &bin_dir,
        )
        .await
        .unwrap());
        // 失败探测不得覆盖旧磁盘条目（旧条目仍可按旧身份读出）。
        assert_eq!(
            version_cache::load_disk_pnpm_major(Some(&cache_file), &old_key),
            Some(10)
        );
    }

    /// 成功探测会落盘，下一次全新冷启动无需再 spawn `pnpm --version`。
    #[tokio::test]
    async fn pnpm_version_disk_cache_persists_successful_probe() {
        let app_services = AppServices::default();
        let _test_guard = TEST_PROCESS_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("profile");
        let pnpm_root = root.path().join("pnpm");
        let binary = pnpm_root.join("bin").join("pnpm.cjs");
        let cache_file = root.path().join("pnpm-version-cache.json");
        let node = root.path().join("node");
        let bin_dir = root.path().join("desktop-bin");
        std::fs::create_dir_all(profile.join("node_modules")).unwrap();
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(pnpm_root.join("package.json"), r#"{"version":"11.2.0"}"#).unwrap();
        std::fs::write(&binary, "").unwrap();

        #[cfg(windows)]
        let user = {
            let path = root.path().join("fake-pnpm.cmd");
            std::fs::write(&path, "@echo off\r\necho 10.0.0\r\n").unwrap();
            path
        };
        #[cfg(not(windows))]
        let user = {
            use std::os::unix::fs::PermissionsExt;
            let path = root.path().join("fake-pnpm");
            std::fs::write(&path, "#!/bin/sh\necho 10.0.0\n").unwrap();
            let mut permissions = std::fs::metadata(&path).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&path, permissions).unwrap();
            path
        };
        assert!(!harness_prefer_bundled_pnpm_from(&app_services.plugin,
            None, Some(&cache_file), &profile, &pnpm_root, &binary,
            Some(&user), &node, &bin_dir,
        )
        .await
        .unwrap());
        let key = (
            dunce::canonicalize(&user).unwrap(),
            std::fs::metadata(&user).unwrap().len(),
            std::fs::metadata(&user).unwrap().modified().unwrap(),
        );
        assert_eq!(
            version_cache::load_disk_pnpm_major(Some(&cache_file), &key),
            Some(10)
        );
    }

    /// issue #449 回归：探测超时、但进程已被强杀并回收干净时，必须降级为
    /// 「用户 pnpm 不可用」（`None` → `ensure_pnpm` 回退捆绑版），而不是把
    /// `PNPM_PROBE_TIMEOUT` 当成整次插件安装的失败。
    #[test]
    fn pnpm_probe_timeout_after_recycled_cleanup_falls_back_to_bundled() {
        let pnpm = PathBuf::from("slow-pnpm");
        let fallback = probe_timeout_or_fallback(
            &pnpm,
            "PNPM_PROBE_TIMEOUT: pnpm version probe exceeded 10 seconds".to_string(),
        );

        assert!(
            fallback.is_none(),
            "recovered probe timeout must degrade to bundled pnpm, not fail the install"
        );
    }
    /// issue #1663 回归：pnpm 12 的 store 版本仍是 v11。CLI 主版本与 store 版本号
    /// 不相等时只能算「无法确认」，绝不能当成不兼容——否则每次安装都会清空
    /// `.modules.yaml`，把整个档案当全新安装重建。
    #[test]
    fn cli_12_with_store_v11_is_not_treated_as_incompatible() {
        let recorded = r"C:\Users\test\AppData\Local\pnpm\store\v11";
        assert_eq!(
            store_compat(recorded, None, Some(12)),
            StoreCompat::Unknown,
            "pnpm 12 (store v11) must not be judged incompatible by CLI major"
        );
        assert_eq!(
            store_compat(recorded, Some(recorded), Some(12)),
            StoreCompat::Matches
        );
        assert_eq!(
            store_compat(
                recorded,
                Some(r"C:\Users\test\AppData\Local\pnpm\store\v10"),
                Some(12)
            ),
            StoreCompat::Differs
        );
    }

    /// store 路径比较：分隔符与末尾分隔符归一化，Windows 上大小写不敏感。
    #[test]
    fn store_paths_equal_normalizes_separators_and_case() {
        assert!(store_paths_equal(
            r"C:\Users\test\AppData\Local\pnpm\store\v11",
            "C:/Users/test/AppData/Local/pnpm/store/v11/"
        ));
        #[cfg(windows)]
        assert!(store_paths_equal(
            r"C:\Users\test\AppData\Local\pnpm\store\v11",
            r"c:\users\test\appdata\local\pnpm\store\v11"
        ));
    }

    /// `pnpm store path` 的输出可能夹带包装脚本的诊断行，只取形似绝对路径的那行。
    #[test]
    fn store_path_probe_takes_the_last_absolute_path_line() {
        let stdout = "pnpm wrapper: running\nC:\\Users\\test\\AppData\\Local\\pnpm\\store\\v11\npnpm wrapper: done\n";
        assert_eq!(
            parse_pnpm_store_path_stdout(stdout).as_deref(),
            Some(r"C:\Users\test\AppData\Local\pnpm\store\v11")
        );
        assert_eq!(parse_pnpm_store_path_stdout("pnpm wrapper: done\n"), None);
    }

    /// issue #449 根因：探测命令必须显式关闭 stdin。corepack 版本未缓存时会先
    /// 等待 "Do you want to continue? [Y/n]" 输入，继承 GUI 进程的 stdin 会让
    /// 探测挂到超时（随后只能强杀）；这里用「读 stdin 才结束」的假 pnpm 走真实
    /// 的有界探测启动方式（`spawn` + 管道），验证 stdin 关闭后立即拿到版本输出。
    ///
    /// 兜底等待：即使回归（stdin 被继承）也只是超时失败并强杀子进程，不会挂住
    /// 测试进程；stdin 恰好是 /dev/null 的非交互环境无法区分两者，此测试在该
    /// 环境下退化为「探测可用性」检查。
    #[cfg(unix)]
    #[test]
    fn pnpm_probe_command_closes_stdin_for_interactive_shims() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        // nosemgrep
        let root = std::env::temp_dir().join(format!(
            "dsh-pnpm-probe-stdin-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        // stdin 关闭 → `read` 立即 EOF；stdin 被继承 → `read` 阻塞。
        let pnpm = root.join("interactive-pnpm");
        std::fs::write(&pnpm, "#!/bin/sh\nread _\nprintf '11.0.0\\n'\n").unwrap();
        let mut permissions = std::fs::metadata(&pnpm).unwrap().permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(&pnpm, permissions).unwrap();

        let mut child = pnpm_probe_command(&pnpm, &[], None, None)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut buffer = String::new();
            let _ = std::io::BufReader::new(stdout).read_to_string(&mut buffer);
            let _ = sender.send(buffer);
        });

        let output = match receiver.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(output) => output,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("pnpm version probe must not inherit stdin (it blocks on input)");
            }
        };
        let status = child.wait().unwrap();
        let _ = reader.join();

        assert!(status.success());
        assert_eq!(output, "11.0.0\n");
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn pnpm_probe_cleanup_monitor_releases_after_process_disappears() {
        let polls = std::sync::atomic::AtomicUsize::new(0);
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            wait_for_probe_cleanup_with(
                || polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2,
                std::time::Duration::from_millis(1),
            ),
        )
        .await
        .expect("cleanup monitor should release after liveness turns false");
        assert_eq!(polls.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn pnpm_probe_cleanup_monitor_stays_fail_closed_while_process_lives() {
        let pending = tokio::time::timeout(
            std::time::Duration::from_millis(5),
            wait_for_probe_cleanup_with(|| true, std::time::Duration::from_millis(1)),
        )
        .await;
        assert!(pending.is_err());
    }

    #[tokio::test]
    async fn exited_probe_releases_its_pid_and_process_guard() {
        let app_services = AppServices::default();
        let _test_guard = TEST_PROCESS_LOCK.lock().await;
        #[cfg(windows)]
        let mut child = {
            use std::os::windows::process::CommandExt;
            std::process::Command::new("cmd.exe")
                .creation_flags(0x08000000)
                .args(["/D", "/C", "exit 0"])
                .spawn()
                .unwrap()
        };
        #[cfg(not(windows))]
        let mut child = std::process::Command::new("sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let pid = child.id();
        assert!(child.wait().unwrap().success());
        let owner = super::super::super::super::process::new_process_owner();
        let pid_guard = PidGuard::set(&app_services.plugin, owner, pid);
        let lock = std::sync::Arc::new(tokio::sync::Mutex::new(()));
        let process_guard = lock.clone().lock_owned().await;
        assert!(lock.try_lock().is_err());
        cleanup_probe(
            ProbeCleanupPending {
            services: app_services.plugin.clone(),
                child: Arc::new(Mutex::new(child)),
                owner,
                _process_guard: process_guard,
                _pid_guard: pid_guard,
            },
            None,
            "PNPM_PROBE_WAIT_TASK_FAILED: test cleanup".to_string(),
        )
        .await
        .unwrap();
        assert_eq!(super::super::super::super::process::active_plugin_pid(&app_services.plugin, owner),
            None);
        assert!(lock.try_lock().is_ok());
    }

    #[tokio::test]
    async fn live_probe_retains_its_pid_and_process_guard_until_exit() {
        let app_services = AppServices::default();
        let _test_guard = TEST_PROCESS_LOCK.lock().await;
        #[cfg(windows)]
        let mut command = {
            use std::os::windows::process::CommandExt;
            let mut command = std::process::Command::new("cmd.exe");
            command
                .creation_flags(0x08000000)
                .args(["/D", "/C", "set /p token="]);
            command
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut command = std::process::Command::new("sh");
            command.args(["-c", "read -r token"]);
            command
        };
        let mut child = command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let owner = super::super::super::super::process::new_process_owner();
        let pid_guard = PidGuard::set(&app_services.plugin, owner, pid);
        let lock = std::sync::Arc::new(tokio::sync::Mutex::new(()));
        let process_guard = lock.clone().lock_owned().await;
        let mut input = child.stdin.take().unwrap();
        let pending = ProbeCleanupPending {
            services: app_services.plugin.clone(),
            child: Arc::new(Mutex::new(child)),
            owner,
            _process_guard: process_guard,
            _pid_guard: pid_guard,
        };
        let release = async {
            wait_for_probe_cleanup(&pending).await;
            pending.release();
        };
        tokio::pin!(release);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), &mut release)
                .await
                .is_err()
        );
        assert_eq!(
            super::super::super::super::process::active_plugin_pid(&app_services.plugin, owner),
            Some(pid)
        );
        assert!(lock.try_lock().is_err());
        use std::io::Write;
        input.write_all(b"done\n").unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), &mut release)
            .await
            .unwrap();
        assert_eq!(super::super::super::super::process::active_plugin_pid(&app_services.plugin, owner),
            None);
        assert!(lock.try_lock().is_ok());
    }

    struct BrokenPipeReader;

    impl std::io::Read for BrokenPipeReader {
        fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "probe output pipe closed",
            ))
        }
    }

    #[test]
    fn pnpm_probe_broken_output_pipe_is_reported_as_fallback_failure() {
        let error = read_probe_pipe(Some(BrokenPipeReader)).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pnpm_major_version_at_probes_the_exact_selected_path() {
        let app_services = AppServices::default();
        let _test_guard = TEST_PROCESS_LOCK.lock().await;
        use std::os::unix::fs::PermissionsExt;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            // nosemgrep
            std::env::temp_dir().join(format!("dsh-pnpm-major-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let selected = root.join("selected-pnpm");
        let other = root.join("other-pnpm");
        std::fs::write(&selected, "#!/bin/sh\nprintf '11.2.0\\n'\n").unwrap();
        std::fs::write(&other, "#!/bin/sh\nprintf '10.9.0\\n'\n").unwrap();
        for path in [&selected, &other] {
            let mut permissions = std::fs::metadata(path).unwrap().permissions();
            permissions.set_mode(0o700);
            std::fs::set_permissions(path, permissions).unwrap();
        }

        for (path, major) in [(&selected, 11), (&other, 10)] {
            assert_eq!(
                pnpm_major_version_at_bounded(&app_services.plugin, path, None, None,
                    new_process_owner())
                    .await
                    .unwrap(),
                Some(major)
            );
        }
        let _ = std::fs::remove_dir_all(root);
    }

    /// 回归 Windows GUI 的陈旧 PATH：pnpm shim 必须解析到桌面端选定的 Node，
    /// 即使 shim 同目录存在冲突的 node，且路径包含空格和 shell 元字符。
    #[cfg(windows)]
    #[tokio::test]
    async fn pnpm_major_version_probe_injects_selected_node_for_cmd_shim() {
        let app_services = AppServices::default();
        let _test_guard = TEST_PROCESS_LOCK.lock().await;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            // nosemgrep
            std::env::temp_dir().join(format!("dsh pnpm cmd major {} {nonce}", std::process::id()));
        let pnpm_dir = root.join("pnpm & corepack");
        let node_dir = root.join("selected node");
        std::fs::create_dir_all(&pnpm_dir).unwrap();
        std::fs::create_dir_all(&node_dir).unwrap();
        let selected = pnpm_dir.join("pnpm.cmd");
        let node = node_dir.join("node.cmd");
        std::fs::write(&selected, "@echo off\r\nnode --version\r\n").unwrap();
        // shim 目录里的冲突运行时若优先会输出 9；选定 Node 必须抢在它前面。
        std::fs::write(pnpm_dir.join("node.cmd"), "@echo off\r\necho 9.0.0\r\n").unwrap();
        std::fs::write(&node, "@echo off\r\necho 11.24.0\r\n").unwrap();

        assert_eq!(
            pnpm_major_version_at_bounded(&app_services.plugin, &selected, Some(&node), None,
                new_process_owner())
                .await
                .unwrap(),
            Some(11)
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn pnpm_probe_rejects_shim_that_breaks_on_space_arguments() {
        let app_services = AppServices::default();
        let _test_guard = TEST_PROCESS_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        let broken = root.path().join("Author Software").join("pnpm.cmd");
        std::fs::create_dir_all(broken.parent().unwrap()).unwrap();
        std::fs::write(
            &broken,
            "@echo off\r\nset \"all=%*\"\r\nif not \"%all%\"==\"%all: =%\" (\r\n  echo 'C:\\Users\\JT\\AppData\\Local\\Author' is not recognized 1>&2\r\n  exit /b 1\r\n)\r\necho 12.4.2\r\n",
        )
        .unwrap();
        assert_eq!(
            pnpm_major_version_at_bounded(&app_services.plugin, &broken, None, None,
                new_process_owner())
                .await
                .unwrap(),
            None
        );

        let healthy = root.path().join("Healthy Dir").join("pnpm.cmd");
        std::fs::create_dir_all(healthy.parent().unwrap()).unwrap();
        std::fs::write(&healthy, "@echo off\r\necho 12.4.2\r\n").unwrap();
        assert_eq!(
            pnpm_major_version_at_bounded(&app_services.plugin, &healthy, None, None,
                new_process_owner())
                .await
                .unwrap(),
            Some(12)
        );
    }

    #[tokio::test]
    async fn pnpm_version_probe_bounds_slow_shims_and_releases_the_process_lock() {
        let app_services = AppServices::default();
        let _test_guard = TEST_PROCESS_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        let pnpm = {
            let pnpm = root.path().join("slow pnpm.cmd");
            std::fs::write(
                &pnpm,
                "@echo off\r\npowershell.exe -NoProfile -NonInteractive -Command \"Start-Sleep -Seconds 20\"\r\necho 11.2.0\r\n",
            )
            .unwrap();
            pnpm
        };
        #[cfg(unix)]
        let pnpm = {
            use std::os::unix::fs::PermissionsExt;
            let pnpm = root.path().join("slow-pnpm");
            std::fs::write(&pnpm, "#!/bin/sh\nsleep 20\nprintf '11.2.0\\n'\n").unwrap();
            std::fs::set_permissions(&pnpm, std::fs::Permissions::from_mode(0o700)).unwrap();
            pnpm
        };
        let started = std::time::Instant::now();
        assert_eq!(
            pnpm_major_version_at_bounded(&app_services.plugin, &pnpm, None, None,
                new_process_owner())
                .await
                .unwrap(),
            None
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(18));
        let process_guard =
            tokio::time::timeout(std::time::Duration::from_secs(1),
                acquire_process_lock(&app_services.plugin))
                .await
                .expect("finished probe must release the process lock")
                .unwrap();
        drop(process_guard);
    }

    #[tokio::test]
    async fn cancelled_probe_keeps_its_pid_and_lock_until_the_child_exits() {
        let app_services = AppServices::default();
        let _test_guard = TEST_PROCESS_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        let release = root.path().join("release");
        #[cfg(windows)]
        let pnpm = {
            let pnpm = root.path().join("held pnpm.cmd");
            let path = release.to_string_lossy().replace('\'', "''");
            std::fs::write(
                &pnpm,
                format!("@echo off\r\npowershell.exe -NoProfile -NonInteractive -Command \"while (-not (Test-Path -LiteralPath '{path}')) {{ Start-Sleep -Milliseconds 25 }}\"\r\necho 11.2.0\r\n"),
            )
            .unwrap();
            pnpm
        };
        #[cfg(unix)]
        let pnpm = {
            use std::os::unix::fs::PermissionsExt;
            let pnpm = root.path().join("held-pnpm");
            let path = release.to_string_lossy().replace('\'', "'\\''");
            std::fs::write(
                &pnpm,
                format!("#!/bin/sh\nwhile [ ! -f '{path}' ]; do sleep 0.025; done\nprintf '11.2.0\\n'\n"),
            )
            .unwrap();
            std::fs::set_permissions(&pnpm, std::fs::Permissions::from_mode(0o700)).unwrap();
            pnpm
        };
        let owner = new_process_owner();
        let command = pnpm_probe_command(&pnpm, &["--version"], None, None);
        let caller_services = app_services.plugin.clone();
        let caller = tokio::spawn(async move {
            // 本用例验证取消后的回收，不验证 10 秒探测上限；并行 E2E 下 PowerShell 启动更慢。
            pnpm_probe_at_bounded_within(&caller_services, &pnpm, command, owner,
                std::time::Duration::from_secs(60))
                .await
        });
        let pid = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if let Some(pid) = super::super::super::super::process::active_plugin_pid(&
                    app_services.plugin, owner) {
                    break pid;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        let retained_pid = super::super::super::super::process::active_plugin_pid(&app_services.plugin,
            owner);
        let held_lock =
            tokio::time::timeout(std::time::Duration::from_millis(50),
                acquire_process_lock(&app_services.plugin))
                .await;
        std::fs::write(release, "done").unwrap();
        // Windows CI 并行跑 E2E 时子进程退出较慢；等子进程退出后锁必须归还。
        let released =
            tokio::time::timeout(std::time::Duration::from_secs(30),
                acquire_process_lock(&app_services.plugin))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(retained_pid, Some(pid));
        assert!(
            held_lock.is_err(),
            "cancelled caller must not release a live probe lock"
        );
        assert_eq!(super::super::super::super::process::active_plugin_pid(&app_services.plugin, owner),
            None);
        drop(released);
    }

    #[tokio::test]
    async fn cleanup_timeout_fails_closed_until_the_waiter_finishes() {
        let app_services = AppServices::default();
        let _test_guard = TEST_PROCESS_LOCK.lock().await;
        #[cfg(windows)]
        let mut child = {
            use std::os::windows::process::CommandExt;
            std::process::Command::new("cmd.exe")
                .creation_flags(0x08000000)
                .args(["/D", "/C", "exit 0"])
                .spawn()
                .unwrap()
        };
        #[cfg(unix)]
        let mut child = std::process::Command::new("sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let pid = child.id();
        child.wait().unwrap();
        let owner = new_process_owner();
        let process_guard = acquire_process_lock(&app_services.plugin).await.unwrap();
        let pending = ProbeCleanupPending {
            services: app_services.plugin.clone(),
            child: Arc::new(Mutex::new(child)),
            owner,
            _process_guard: process_guard,
            _pid_guard: PidGuard::set(&app_services.plugin, owner, pid),
        };
        let (release, held) = tokio::sync::oneshot::channel::<()>();
        let waiter = tauri::async_runtime::spawn(async move {
            held.await.unwrap();
            Err(std::io::Error::other("probe output pipe closed"))
        });
        let started = std::time::Instant::now();
        let result = cleanup_probe(
            pending,
            Some(waiter),
            "PNPM_PROBE_WAIT_TASK_FAILED: held waiter".to_string(),
        )
        .await;
        let retained_pid = super::super::super::super::process::active_plugin_pid(&app_services.plugin,
            owner);
        let blocked =
            tokio::time::timeout(std::time::Duration::from_millis(50),
                acquire_process_lock(&app_services.plugin))
                .await;
        release.send(()).unwrap();
        let released = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while super::super::super::super::process::active_plugin_pid(&app_services.plugin,
                owner).is_some() {
                tokio::task::yield_now().await;
            }
            acquire_process_lock(&app_services.plugin).await
        })
        .await
        .unwrap()
        .unwrap();
        assert!(result
            .unwrap_err()
            .starts_with("PNPM_PROBE_CLEANUP_TIMEOUT:"));
        assert!(started.elapsed() < std::time::Duration::from_secs(7));
        assert_eq!(retained_pid, Some(pid));
        assert!(blocked
            .unwrap()
            .unwrap_err()
            .starts_with("PNPM_PROBE_WAIT_TASK_FAILED:"));
        assert_eq!(super::super::super::super::process::active_plugin_pid(&app_services.plugin, owner),
            None);
        drop(released);
    }

    #[tokio::test]
    async fn failed_tree_termination_retains_guards_even_after_root_exit() {
        let app_services = AppServices::default();
        let _test_guard = TEST_PROCESS_LOCK.lock().await;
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
            command
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        ));
        let pid = child.lock().unwrap().id();
        let owner = new_process_owner();
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        let pending = ProbeCleanupPending {
            services: app_services.plugin.clone(),
            child: child.clone(),
            owner,
            _process_guard: lock.clone().lock_owned().await,
            _pid_guard: PidGuard::set(&app_services.plugin, owner, pid),
        };
        let waiting_child = child.clone();
        let waiter =
            tauri::async_runtime::spawn_blocking(move || wait_for_probe_output(&waiting_child));
        let mut monitor = monitor_probe_cleanup(
            pending,
            Some(waiter),
            "PNPM_PROBE_TIMEOUT: injected tree termination failure".to_string(),
            |_| false,
        );
        let exited = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while child.lock().unwrap().try_wait().unwrap().is_none() {
                tokio::time::sleep(PNPM_PROBE_REAP_RETRY_INTERVAL).await;
            }
        })
        .await;
        let failure = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if let Err(reason) = acquire_process_lock(&app_services.plugin).await
                    && reason.starts_with("PNPM_PROBE_TREE_CLEANUP_FAILED:")
                {
                    break reason;
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        let retained_pid = super::super::super::super::process::active_plugin_pid(&app_services.plugin,
            owner);
        let lock_held = lock.try_lock().is_err();
        let retained = tokio::time::timeout(std::time::Duration::from_millis(50), &mut monitor)
            .await
            .is_err();
        if retained {
            monitor.abort();
            let _ = monitor.await;
        }
        super::super::super::super::process::clear_process_cleanup_failed(&app_services.plugin, owner);
        if exited.is_err() {
            let mut child = child.lock().unwrap();
            let _ = child.kill();
            let _ = child.wait();
        }
        assert!(
            exited.is_ok(),
            "root fallback must kill the real probe child"
        );
        assert!(
            failure.is_ok(),
            "root exit must not clear unconfirmed tree cleanup"
        );
        assert!(retained, "tree failure must retain the cleanup monitor");
        assert!(lock_held, "tree failure must retain the process guard");
        assert_eq!(retained_pid, Some(pid));
        assert_eq!(super::super::super::super::process::active_plugin_pid(&app_services.plugin, owner),
            None);
        assert!(lock.try_lock().is_ok());
    }

    #[test]
    fn store_major_parsed_from_modules_yaml() {
        // 真实 pnpm v10 写入的 .modules.yaml：storeDir 指向 store\v10
        let content = "\
lockfileVersion: '9.0'
settings:
  autoInstallPeers: true
  excludeLinksFromLockfile: false
dependencies:
  '@deepseek-ai/dsh-base': 0.0.4
  '@deepseek-ai/dsh-web-app': 0.0.4
storeDir: C:\\Users\\test\\AppData\\Local\\pnpm\\store\\v10
virtualStoreDir: node_modules/.pnpm
";
        assert_eq!(parse_store_major_from_modules_yaml(content), Some(10));
    }

    #[test]
    fn store_major_supports_unix_and_quoted_paths() {
        assert_eq!(
            parse_store_major_from_modules_yaml(
                "storeDir: /home/test/.local/share/pnpm/store/v11\n"
            ),
            Some(11)
        );
        assert_eq!(
            parse_store_major_from_modules_yaml("storeDir: \"C:\\\\pnpm store\\\\v3\"\n"),
            Some(3)
        );
    }

    #[test]
    fn store_major_missing_when_no_store_dir() {
        // 档案尚未装过依赖：无 storeDir 段 → None
        assert_eq!(
            parse_store_major_from_modules_yaml("lockfileVersion: '9.0'\n"),
            None
        );
        assert_eq!(parse_store_major_from_modules_yaml(""), None);
        // storeDir 存在但没有版本段（理论上不该出现）→ 无法判定主版本
        assert_eq!(
            parse_store_major_from_modules_yaml("storeDir: C:\\Users\\x\\pnpm\\store\n"),
            None
        );
    }

    #[test]
    fn store_dir_parsed_for_handoff_to_pnpm() {
        // 解析必须保留记录原文（含 v10 版本段），由 strip_store_version 决定下传什么
        let content = "\
hoistPattern:
  - '*'
storeDir: C:\\Users\\test\\AppData\\Local\\pnpm\\store\\v10
virtualStoreDir: node_modules/.pnpm
";
        assert_eq!(
            parse_store_dir_from_modules_yaml(content).as_deref(),
            Some("C:\\Users\\test\\AppData\\Local\\pnpm\\store\\v10")
        );
        assert_eq!(
            parse_store_dir_from_modules_yaml("storeDir: /home/test/.local/share/pnpm/store/v11\n")
                .as_deref(),
            Some("/home/test/.local/share/pnpm/store/v11")
        );
        // YAML 双引号形式：去引号并把 `\\` 还原成单个反斜杠
        assert_eq!(
            parse_store_dir_from_modules_yaml("storeDir: \"C:\\\\pnpm store\\\\v3\"\n").as_deref(),
            Some("C:\\pnpm store\\v3")
        );
        assert_eq!(
            parse_store_dir_from_modules_yaml("storeDir: 'D:\\.pnpm-store\\v10'\n").as_deref(),
            Some("D:\\.pnpm-store\\v10")
        );
        // 缺失 / 空值 → None（全新档案不注入环境变量）
        assert_eq!(parse_store_dir_from_modules_yaml("storeDir:\n"), None);
        assert_eq!(
            parse_store_dir_from_modules_yaml("lockfileVersion: '9.0'\n"),
            None
        );
    }

    /// 回归：pnpm 11 把 `.modules.yaml` 写成 JSON 流结构（`"storeDir": "..."`）。
    /// 旧实现按行前缀匹配裸 `storeDir:`，对真实文件恒定失败，导致 store 主版本
    /// 感知、元数据重置与 store 下传全部静默失效。
    #[test]
    fn store_dir_parsed_from_json_modules_yaml() {
        let content = r#"{
  "hoistPattern": [
    "*"
  ],
  "layoutVersion": 5,
  "storeDir": "/Users/ruan/Library/pnpm/store/v11",
  "virtualStoreDir": "node_modules/.pnpm"
}"#;
        assert_eq!(
            parse_store_dir_from_modules_yaml(content).as_deref(),
            Some("/Users/ruan/Library/pnpm/store/v11")
        );
        assert_eq!(parse_store_major_from_modules_yaml(content), Some(11));

        // JSON 双引号里的 `\\` 由解析器还原为单个反斜杠（Windows 档案同样命中）。
        let windows = r#"{"storeDir": "C:\\Users\\test\\AppData\\Local\\pnpm\\store\\v10"}"#;
        assert_eq!(
            parse_store_dir_from_modules_yaml(windows).as_deref(),
            Some(r"C:\Users\test\AppData\Local\pnpm\store\v10")
        );
        assert_eq!(parse_store_major_from_modules_yaml(windows), Some(10));

        // 合法 JSON 但没有 storeDir（或值不是字符串）→ 仍视为未知
        assert_eq!(parse_store_dir_from_modules_yaml("{}"), None);
        assert_eq!(
            parse_store_dir_from_modules_yaml(r#"{"storeDir": 5}"#),
            None
        );
    }

    #[test]
    fn store_base_dir_strips_trailing_pnpm_version_segment() {
        assert_eq!(
            strip_store_version("C:\\Users\\test\\AppData\\Local\\pnpm\\store\\v10"),
            "C:\\Users\\test\\AppData\\Local\\pnpm\\store"
        );
        assert_eq!(
            strip_store_version("/home/test/.local/share/pnpm/store/v11"),
            "/home/test/.local/share/pnpm/store"
        );
        // 含空格/以分隔符结尾的写法
        assert_eq!(
            strip_store_version("/Users/gao/Library/pnpm/store/v10/"),
            "/Users/gao/Library/pnpm/store"
        );
        assert_eq!(
            strip_store_version("D:\\.pnpm-store\\v3"),
            "D:\\.pnpm-store"
        );
    }

    #[test]
    fn store_base_dir_keeps_paths_without_version_segment() {
        // 末尾不是 v<数字>：原样返回，避免把用户自定的 store 目录名吃掉
        assert_eq!(
            strip_store_version("C:\\Users\\x\\pnpm\\store"),
            "C:\\Users\\x\\pnpm\\store"
        );
        assert_eq!(
            strip_store_version("/mnt/pnpm-store-v10"),
            "/mnt/pnpm-store-v10"
        );
        assert_eq!(strip_store_version("/mnt/v-store"), "/mnt/v-store");
        assert_eq!(strip_store_version("v10"), "v10");
        assert_eq!(strip_store_version(""), "");
    }

    /// 探测 PATH 必须与 `build_plugin_envs`（安装子进程）同序：桌面端 shim 目录在
    /// 首位，然后才是选定 Node 与用户 pnpm 所在目录。顺序不一致时探测与安装可能
    /// 解析到不同的 pnpm，`ensure_pnpm` 据探测结果选出的主版本与实际安装的不相符。
    #[test]
    fn probe_path_puts_desktop_shim_dir_first() {
        let path = pnpm_probe_path(
            Path::new("/user/bin/pnpm"),
            Some(Path::new("/opt/node/bin/node")),
            Some(Path::new("/desktop/bin")),
        )
        .unwrap();
        let entries: Vec<String> = std::env::split_paths(&path)
            .map(|entry| entry.to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries[0], "/desktop/bin");
        assert_eq!(entries[1], "/opt/node/bin");
        assert_eq!(entries[2], "/user/bin");
    }

    /// 不注入桌面 shim 目录（按精确路径探测）时保持原有顺序，不凭空插入空目录。
    #[test]
    fn probe_path_without_bin_dir_keeps_node_first() {
        let path = pnpm_probe_path(
            Path::new("/user/bin/pnpm"),
            Some(Path::new("/opt/node/bin/node")),
            None,
        )
        .unwrap();
        let entries: Vec<String> = std::env::split_paths(&path)
            .map(|entry| entry.to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries[0], "/opt/node/bin");
        assert_eq!(entries[1], "/user/bin");
    }

    #[test]
    fn pnpm_probe_command_drops_inherited_pnpm_handoff_vars() {
        let command = pnpm_probe_command(Path::new("pnpm"), &["--version"], None, None);
        let removed: Vec<String> = command
            .get_envs()
            .filter_map(|(key, value)| {
                if value.is_none() {
                    Some(key.to_string_lossy().into_owned())
                } else {
                    None
                }
            })
            .collect();

        for key in [
            "DSH_PREFER_BUNDLED_PNPM",
            "DSH_PNPM_BIN",
            "DSH_PNPM",
            "DSH_PNPM_CLI",
            "DSH_TOOLCHAIN_PNPM_CLI",
            "DSH_TOOLCHAIN_PNPM_NATIVE",
        ] {
            assert!(
                removed.iter().any(|removed| removed == key),
                "{key} must not leak into the probe environment: {removed:?}"
            );
        }
    }
}
