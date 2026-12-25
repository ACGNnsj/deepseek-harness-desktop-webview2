use super::*;

#[cfg(test)]
pub(super) mod tests {
    use super::super::*;
    use std::fs;

    #[cfg(windows)]
    fn hidden_node_command(node: &Path) -> std::process::Command {
        use std::os::windows::process::CommandExt;
        let mut command = std::process::Command::new(node);
        command.creation_flags(0x08000000);
        command
    }

    #[cfg(not(windows))]
    fn hidden_node_command(node: &Path) -> std::process::Command {
        std::process::Command::new(node)
    }

    fn write(path: &PathBuf, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    /// 回归：非法 UTF-8 行（中文 Windows 下 python 插件输出 GBK 的典型形态）
    /// 绝不能让读取器中断——旧实现 break 会关闭管道读端，dsh 下次写 stderr
    /// 收到 EPIPE 以退出码 1 崩溃，表现为 Harness 崩溃循环 + WebView 卡在
    /// "Loading plugins"。
    #[test]
    fn drain_keeps_reading_after_invalid_utf8_lines() {
        let app_services = AppServices::default();
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh_drain_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let log = dir.join("out.log");

        // "因为测试" 的 GBK 编码（与系统 ANSI 代码页 936 输出一致）
        let mut data = b"first line\n".to_vec();
        data.extend_from_slice(b"\xd2\xf2\xce\xaa\xb2\xe2\xca\xd4\n");
        data.extend_from_slice(b"second line\n");

        drain_subprocess_output(
            &app_services.workflow,
            std::io::BufReader::new(std::io::Cursor::new(data)),
            log.clone(),
            log::Level::Warn,
            |_| {},
        );

        let content = fs::read_to_string(&log).unwrap();
        assert!(
            content.contains("first line"),
            "first line must be logged, got: {content:?}"
        );
        assert!(
            content.contains("second line"),
            "reader must NOT stop at invalid UTF-8 (old code broke and closed the pipe); got: {content:?}"
        );
        // 非法 UTF-8 不再直接 lossy：Windows 先按 ANSI 代码页解码（zh-CN 的 936 还原
        // 中文，en-US 的 1252 也是可读字符），只有连 ANSI 都解不出时才回落 U+FFFD。
        // 逐字断言会绑死 runner 的代码页，故这里只断言「没走 lossy 快路」。
        #[cfg(windows)]
        assert!(
            !content.contains('\u{FFFD}'),
            "Windows 上非法 UTF-8 必须走 ANSI 代码页解码，got: {content:?}"
        );
        #[cfg(not(windows))]
        assert!(content.contains('\u{FFFD}'));
        let _ = fs::remove_dir_all(&dir);
    }

    /// `log::Level` 与日志名称的映射。
    #[test]
    fn log_level_name_maps_streams() {
        assert_eq!(log_level_name(log::Level::Warn), "stderr");
        assert_eq!(log_level_name(log::Level::Info), "stdout");
        assert_eq!(log_level_name(log::Level::Debug), "stdout");
    }

    /// 行尾处理与旧 `lines()` 行为一致：\n 与 \r\n 均被剥离。
    #[test]
    fn drain_strips_line_endings() {
        let app_services = AppServices::default();
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh_drain_crlf_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let log = dir.join("out.log");

        drain_subprocess_output(
            &app_services.workflow,
            std::io::BufReader::new(std::io::Cursor::new(b"a\r\nb\n".to_vec())),
            log.clone(),
            log::Level::Info,
            |_| {},
        );

        let content = fs::read_to_string(&log).unwrap();
        assert_eq!(content, "a\nb\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn output_readers_report_only_this_attempts_stderr_signature() {
        let app_services = AppServices::default();
        let root = tempfile::tempdir().unwrap();
        let log = root.path().join("dsh-web.log");
        let mut data = b"duplicate loader entry\n".to_vec();
        data.extend_from_slice(&vec![b'x'; 256 * 1024]);
        data.extend_from_slice(b"\nlast stderr line\n");
        let duplicate = spawn_output_readers(
            &super::super::super::instances::ProfileCtx::for_profile("default"),
            &app_services.workflow,
            Some(std::io::Cursor::new(b"stdout ready\n".to_vec())),
            Some(std::io::Cursor::new(data)),
            log.clone(),
        )
        .unwrap();
        let timeout = Duration::from_secs(5);
        assert!(duplicate.recv_timeout(timeout).unwrap());
        assert!(!duplicate.recv_timeout(timeout).unwrap());
        let content = fs::read_to_string(&log).unwrap();
        assert!(content.contains("last stderr line\n"));

        let clean = spawn_output_readers(
            &super::super::super::instances::ProfileCtx::for_profile("default"),
            &app_services.workflow,
            Some(std::io::Cursor::new(b"duplicate loader entry\n".to_vec())),
            Some(std::io::Cursor::new(b"unrelated error\n".to_vec())),
            log,
        )
        .unwrap();
        assert!(!clean.recv_timeout(timeout).unwrap());
    }

    #[test]
    fn append_keeps_the_new_line_in_current_log_when_size_limit_is_reached() {
        let app_services = AppServices::default();
        let root = tempfile::tempdir().unwrap();
        let log = root.path().join("dsh-web.log");
        let previous = vec![b'x'; 5 * 1024 * 1024];
        fs::write(&log, &previous).unwrap();
        let marker = "ERROR HARNESS_FATAL_REPORT: C:/logs/harness-fatal-42.json";

        append_log(&app_services.workflow, &log, marker);

        assert_eq!(fs::read_to_string(&log).unwrap(), format!("{marker}\n"));
        assert_eq!(
            fs::read(root.path().join("dsh-web.log.1")).unwrap(),
            previous
        );
        append_log(&app_services.workflow, &log, "next output");
        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            format!("{marker}\nnext output\n")
        );
    }

    /// 模拟连续 5 次启动，验证磁盘上始终只保留最近 `keep` 份日志，
    /// 且每次启动都会新建当前日志文件。
    #[test]
    fn rotate_keeps_only_last_three_starts() {
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh_rotate_test_{}", std::process::id()));
        let log = dir.join("dsh-web.log");
        let _ = fs::remove_dir_all(&dir);

        for i in 0..5 {
            // 每次启动前，当前日志写入上一批内容后轮转（与 sponsor 流程一致）
            write(&log, &format!("start {i} content\n"));
            rotate_service_log(&log, 3);
            // 轮转后当前文件应为空（尚未写入本次内容）
            assert_eq!(fs::read_to_string(&log).unwrap_or_default(), "");
            // 只允许保留 .0/.1/.2 三份
            assert!(!dir.join("dsh-web.log.3").exists());
            assert!(!dir.join("dsh-web.log.4").exists());
        }

        // 最后一次循环后：当前为空、.1 = start 4、.2 = start 3
        assert_eq!(fs::read_to_string(&log).unwrap_or_default(), "");
        assert!(
            fs::read_to_string(dir.join("dsh-web.log.1"))
                .unwrap()
                .contains("start 4")
        );
        assert!(
            fs::read_to_string(dir.join("dsh-web.log.2"))
                .unwrap()
                .contains("start 3")
        );
        assert!(!dir.join("dsh-web.log.3").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    /// 被占用时等到预算耗尽才返回 false；端口回落为空闲后立即返回 true，
    /// 这正是「结束进程后不再固定睡 800ms」的依据。
    #[test]
    fn wait_for_port_release_bounds_the_wait_and_returns_as_soon_as_the_port_frees() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let started = std::time::Instant::now();
        assert!(!wait_for_port_release(port, Duration::from_millis(200)));
        assert!(
            started.elapsed() >= Duration::from_millis(200),
            "an occupied port must be waited on until the budget runs out"
        );
        drop(listener);
        let started = std::time::Instant::now();
        assert!(wait_for_port_release(port, Duration::from_millis(200)));
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "a released port must not be waited on"
        );
    }

    /// 回归（issue #1021）：Windows 上具体地址与通配地址的绑定互不冲突
    /// （`127.0.0.1:3080` 与 `0.0.0.0:3080` 可同时绑上），只探回环会把绑在
    /// `0.0.0.0` 的 harness 判成「端口空闲」，桌面端据此永远报未监听、
    /// 启动必然超时。两种绑定都必须被识别为占用，端口释放后则读作空闲。
    #[test]
    fn is_port_in_use_detects_wildcard_and_loopback_listeners() {
        for bind_addr in ["127.0.0.1:0", "0.0.0.0:0"] {
            let listener = TcpListener::bind(bind_addr).unwrap();
            let port = listener.local_addr().unwrap().port();
            assert!(
                is_port_in_use(port),
                "a listener on {bind_addr} must read as occupying port {port}"
            );
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        assert!(!is_port_in_use(port), "a released port must read as free");
    }

    /// keep=0 时把当前日志也删掉。
    #[test]
    fn rotate_with_keep_zero_removes_all() {
        // nosemgrep
        let dir = std::env::temp_dir().join(format!("dsh_rotate_zero_{}", std::process::id()));
        let log = dir.join("dsh-web.log");
        let _ = fs::remove_dir_all(&dir);
        write(&log, "x");
        write(&dir.join("dsh-web.log.1"), "x");
        rotate_service_log(&log, 0);
        assert!(!log.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 回归（issue #1709）：launchd `PATH` 不含 `/bin` 时，工具解析必须命中系统目录
    /// 里的绝对路径，而不是回落成裸名让 `Command` 按被污染的 `PATH` 查找。
    #[test]
    fn resolve_system_tool_prefers_an_existing_absolute_path() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        let usr_bin = root.path().join("usr").join("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&usr_bin).unwrap();
        fs::write(usr_bin.join("ps"), b"").unwrap();
        fs::write(bin.join("lsof"), b"").unwrap();

        assert_eq!(
            resolve_system_tool_in(&[bin.as_path(), usr_bin.as_path()], "ps"),
            usr_bin.join("ps").into_os_string()
        );
        assert_eq!(
            resolve_system_tool_in(&[bin.as_path(), usr_bin.as_path()], "lsof"),
            bin.join("lsof").into_os_string()
        );
        assert_eq!(
            resolve_system_tool_in(&[bin.as_path(), usr_bin.as_path()], "kill"),
            OsString::from("kill")
        );
    }

    #[test]
    fn detached_log_relay_rotates_complete_lines_without_loss() {
        let node = crate::service::workflow::test_runtime_executable()
            .expect("relay rotation test requires a Node runtime");
        let root = tempfile::tempdir().unwrap();
        let log = root.path().join("dsh-web.log");
        let mut child = hidden_node_command(&node)
            .args(["-e", HARNESS_LOG_RELAY_SCRIPT])
            .env("DSH_LOG_RELAY_PATH", &log)
            .env("DSH_LOG_RELAY_MAX_BYTES", "12")
            .env("DSH_LOG_RELAY_BACKUPS", "2")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"line1\nline2\nline3\nline4\nline5\nline6\n")
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read_to_string(&log).unwrap(), "line5\nline6\n");
        assert_eq!(
            fs::read_to_string(root.path().join("dsh-web.log.1")).unwrap(),
            "line3\nline4\n"
        );
        assert_eq!(
            fs::read_to_string(root.path().join("dsh-web.log.2")).unwrap(),
            "line1\nline2\n"
        );
    }

    #[test]
    fn detached_log_relay_retries_temporary_write_failure_without_losing_lines() {
        let node = crate::service::workflow::test_runtime_executable()
            .expect("relay regression test requires a Node runtime");
        let root = tempfile::tempdir().unwrap();
        let log = root.path().join("dsh-web.log");
        fs::create_dir(&log).unwrap();
        let mut command = hidden_node_command(&node);
        command
            .args(["-e", HARNESS_LOG_RELAY_SCRIPT])
            .env("DSH_LOG_RELAY_PATH", &log)
            .env("DSH_LOG_RELAY_MAX_BYTES", "4096")
            .env("DSH_LOG_RELAY_BACKUPS", "2")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());
        #[cfg(target_os = "linux")]
        {
            let stat = fs::read_to_string("/proc/self/stat").unwrap();
            let (_, tail) = stat.rsplit_once(')').unwrap();
            let start = tail.split_whitespace().nth(19).unwrap();
            command
                .env("DSH_LOG_RELAY_HARNESS_PID", std::process::id().to_string())
                .env("DSH_LOG_RELAY_HARNESS_START", start);
        }
        let mut child = command.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let expected = "dsh web: http://127.0.0.1:41234/?token=retry\n";
        stdin.write_all(expected.as_bytes()).unwrap();
        stdin.flush().unwrap();
        thread::sleep(Duration::from_millis(300));
        assert!(fs::symlink_metadata(&log).unwrap().is_dir());
        fs::remove_dir(&log).unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if fs::read_to_string(&log).is_ok_and(|content| content == expected) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "relay did not retry the buffered launch URL after the path recovered"
            );
            thread::sleep(Duration::from_millis(20));
        }
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read_to_string(&log).unwrap(), expected);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn detached_log_relay_stops_retrying_after_owner_generation_exits() {
        let node = crate::service::workflow::test_runtime_executable()
            .expect("relay owner-exit test requires a Node runtime");
        let root = tempfile::tempdir().unwrap();
        let log = root.path().join("dsh-web.log");
        fs::create_dir(&log).unwrap();
        let mut child = hidden_node_command(&node)
            .args(["-e", HARNESS_LOG_RELAY_SCRIPT])
            .env("DSH_LOG_RELAY_PATH", &log)
            .env("DSH_LOG_RELAY_MAX_BYTES", "4096")
            .env("DSH_LOG_RELAY_BACKUPS", "2")
            .env("DSH_LOG_RELAY_HARNESS_PID", u32::MAX.to_string())
            .env("DSH_LOG_RELAY_HARNESS_START", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(b"dsh web: http://127.0.0.1:41234/?token=orphaned\n")
            .unwrap();
        stdin.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "orphaned relay kept retrying");
            thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "orphaned relay exited with {status}");
        assert!(fs::symlink_metadata(&log).unwrap().is_dir());
        fs::remove_dir(&log).unwrap();
        thread::sleep(Duration::from_millis(250));
        assert!(
            !log.exists(),
            "orphaned relay recreated the log after its owner generation exited"
        );
        drop(stdin);
    }

    #[test]
    fn detached_log_relay_bounds_diagnostic_backlog_and_keeps_launch_url() {
        let node = crate::service::workflow::test_runtime_executable()
            .expect("relay bounded-buffer test requires a Node runtime");
        let root = tempfile::tempdir().unwrap();
        let log = root.path().join("dsh-web.log");
        fs::create_dir(&log).unwrap();
        let mut child = hidden_node_command(&node)
            .args(["-e", HARNESS_LOG_RELAY_SCRIPT])
            .env("DSH_LOG_RELAY_PATH", &log)
            .env("DSH_LOG_RELAY_MAX_BYTES", "1024")
            .env("DSH_LOG_RELAY_BACKUPS", "2")
            .env("DSH_LOG_RELAY_PORT", "41234")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut payload =
            String::from("dsh web: http://127.0.0.1:9999/?token=stale\n");
        let url = "dsh web: http://127.0.0.1:41234/?token=bounded&foo=bar\n";
        payload.push_str(url);
        for index in 0..2000 {
            payload.push_str(&format!(
                "diagnostic-{index:04}: padding padding padding padding\n"
            ));
        }
        stdin.write_all(payload.as_bytes()).unwrap();
        stdin.flush().unwrap();
        thread::sleep(Duration::from_millis(400));
        assert!(fs::symlink_metadata(&log).unwrap().is_dir());
        fs::remove_dir(&log).unwrap();
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut persisted = String::default();
        for suffix in ["", ".1", ".2"] {
            let path = root.path().join(format!("dsh-web.log{suffix}"));
            if let Ok(content) = fs::read_to_string(path) {
                persisted.push_str(&content);
            }
        }
        assert!(
            persisted.contains(url.trim_end()),
            "bounded backlog lost launch URL; persisted tail: {:?}",
            &persisted[persisted.len().saturating_sub(300)..]
        );
        assert!(
            !persisted.contains("token=stale"),
            "relay kept an invalid-port launch URL instead of the valid one"
        );
        assert!(
            persisted.len() < 8 * 1024,
            "relay persisted {} bytes instead of bounding its backlog",
            persisted.len()
        );
        assert_eq!(
            fs::read_to_string(super::super::detached_control_log_path(&log)).unwrap(),
            url
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn detached_log_relay_releases_normal_stream_when_owner_exits_without_eof() {
        let node = crate::service::workflow::test_runtime_executable()
            .expect("relay normal-owner-exit test requires a Node runtime");
        let root = tempfile::tempdir().unwrap();
        let log = root.path().join("dsh-web.log");
        let mut owner = hidden_node_command(&node)
            .args(["-e", "setInterval(() => {}, 1000)"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let owner_stat = fs::read_to_string(format!("/proc/{}/stat", owner.id())).unwrap();
        let owner_start = owner_stat
            .rsplit_once(')')
            .unwrap()
            .1
            .split_whitespace()
            .nth(19)
            .unwrap()
            .to_string();
        let mut child = hidden_node_command(&node)
            .args(["-e", HARNESS_LOG_RELAY_SCRIPT])
            .env("DSH_LOG_RELAY_PATH", &log)
            .env("DSH_LOG_RELAY_MAX_BYTES", "4096")
            .env("DSH_LOG_RELAY_BACKUPS", "2")
            .env("DSH_LOG_RELAY_PORT", "41234")
            .env("DSH_LOG_RELAY_HARNESS_PID", owner.id().to_string())
            .env("DSH_LOG_RELAY_HARNESS_START", owner_start)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let expected = "dsh web: http://127.0.0.1:41234/?token=normal-exit\n";
        stdin.write_all(expected.as_bytes()).unwrap();
        stdin.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if fs::read_to_string(&log).is_ok_and(|content| content == expected) {
                break;
            }
            assert!(Instant::now() < deadline, "relay did not flush normal output");
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            fs::read_to_string(super::super::detached_control_log_path(&log)).unwrap(),
            expected
        );
        owner.kill().unwrap();
        owner.wait().unwrap();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                panic!("relay stayed alive after normal owner exit while stdin remained open");
            }
            thread::sleep(Duration::from_millis(20));
        };
        drop(stdin);
        assert!(status.success(), "relay exited with {status}");
        assert_eq!(fs::read_to_string(&log).unwrap(), expected);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn detached_log_relay_discards_failed_backlog_after_owner_exits() {
        let node = crate::service::workflow::test_runtime_executable()
            .expect("relay failed-backlog owner-exit test requires a Node runtime");
        let root = tempfile::tempdir().unwrap();
        let log = root.path().join("dsh-web.log");
        fs::create_dir(&log).unwrap();
        let mut owner = hidden_node_command(&node)
            .args(["-e", "setInterval(() => {}, 1000)"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let owner_stat = fs::read_to_string(format!("/proc/{}/stat", owner.id())).unwrap();
        let owner_start = owner_stat
            .rsplit_once(')')
            .unwrap()
            .1
            .split_whitespace()
            .nth(19)
            .unwrap()
            .to_string();
        let mut child = hidden_node_command(&node)
            .args(["-e", HARNESS_LOG_RELAY_SCRIPT])
            .env("DSH_LOG_RELAY_PATH", &log)
            .env("DSH_LOG_RELAY_MAX_BYTES", "4096")
            .env("DSH_LOG_RELAY_BACKUPS", "2")
            .env("DSH_LOG_RELAY_PORT", "41234")
            .env("DSH_LOG_RELAY_HARNESS_PID", owner.id().to_string())
            .env("DSH_LOG_RELAY_HARNESS_START", owner_start)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let expected = "dsh web: http://127.0.0.1:41234/?token=discard-backlog\n";
        let partial_tail = "partial-tail-must-not-be-flushed-after-owner-exit";
        stdin
            .write_all(format!("{expected}{partial_tail}").as_bytes())
            .unwrap();
        stdin.flush().unwrap();
        let control_path = super::super::detached_control_log_path(&log);
        let mut deadline = Instant::now() + Duration::from_secs(5);
        while !fs::read_to_string(&control_path).is_ok_and(|content| content == expected) {
            assert!(Instant::now() < deadline, "relay did not record its control line");
            thread::sleep(Duration::from_millis(10));
        }
        // 主日志路径此时是目录，完整行写入失败并留下失败积压；恢复可写路径后重试只写完整行。
        thread::sleep(Duration::from_millis(150));
        assert!(fs::symlink_metadata(&log).unwrap().is_dir());
        fs::remove_dir(&log).unwrap();
        deadline = Instant::now() + Duration::from_secs(5);
        while !fs::read_to_string(&log).is_ok_and(|content| content == expected) {
            assert!(Instant::now() < deadline, "relay did not flush the complete line");
            thread::sleep(Duration::from_millis(10));
        }
        // 剩余 partial 仍带失败积压标记；owner 退出时 watchdog 不得把它重写到已停服日志。
        owner.kill().unwrap();
        owner.wait().unwrap();
        deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                panic!("relay did not exit after owner exited with a failed backlog");
            }
            thread::sleep(Duration::from_millis(20));
        };
        drop(stdin);
        assert!(status.success(), "relay exited with {status}");
        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            expected,
            "relay rewrote failed backlog after its owner exited"
        );
    }

    #[test]
    fn detached_output_tail_recovers_control_line_published_after_first_open() {
        let app_services = AppServices::default();
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};

        let root = tempfile::tempdir().unwrap();
        let log_path = root.path().join("dsh-web.log");
        let pid_path = root.path().join(".harness.pid");
        let pid = 424243;
        let port = 41234;
        let expected = "http://127.0.0.1:41234/?token=rotated-before-first-open";
        let control_line = format!("dsh web: {expected}\n");
        fs::write(
            root.path().join("dsh-web.log.1"),
            format!("booting\n{control_line}rotated diagnostics\n"),
        )
        .unwrap();
        fs::write(
            &log_path,
            "active generation diagnostics longer than the pre-rotation offset\n",
        )
        .unwrap();
        super::super::super::daemon::write_marker(
            &pid_path,
            &super::super::super::daemon::HarnessMarker {
                pid,
                port,
                requested_port: Some(port),
                launch_url: None,
            },
        )
        .unwrap();
        struct StopTailOnDrop(Arc<AtomicBool>);
        impl Drop for StopTailOnDrop {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let generation: super::super::super::instances::LaunchUrl = Arc::new(Mutex::new(None));
        let progress = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let alive = Arc::new(AtomicBool::new(true));
        let stop_tail = StopTailOnDrop(alive.clone());
        let stdout_alive = alive.clone();
        let stdout_generation = generation.clone();
        let stdout_progress = progress.clone();
        let stdout_log = log_path.clone();
        let stdout_marker = pid_path.clone();
        let handle = thread::spawn(move || {
            tail_harness_output(
                            HarnessOutputTail {
                    log_path: stdout_log,
                    start_offset: 16,
                    pid,
                    port,
                    pid_path: stdout_marker,
                    generation: stdout_generation,
                    progress: stdout_progress,
                    source: TailSource::Stdout,
                    signature: None,
                },
                || stdout_alive.load(Ordering::SeqCst),
                app_services.workflow.clone(),
            );
        });
        let mut deadline = Instant::now() + Duration::from_secs(5);
        while progress.load(Ordering::Relaxed) < 1 {
            assert!(
                Instant::now() < deadline,
                "tailer did not open the rotated active generation"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert!(generation.lock().unwrap().is_none());
        // 首次打开后才发布旁路，复现读取空旁路与 relay 轮转之间的窗口。
        fs::write(super::super::detached_control_log_path(&log_path), &control_line).unwrap();
        deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let captured = generation
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|(_, url)| url == expected);
            let persisted = super::super::super::daemon::read_marker(&pid_path)
                .and_then(|marker| marker.launch_url);
            if captured && persisted.as_deref() == Some(expected) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "first-open rotation lost the launch URL: captured={captured}, marker={persisted:?}",
            );
            thread::sleep(Duration::from_millis(10));
        }
        drop(stop_tail);
        handle.join().unwrap();
    }

    #[test]
    fn detached_output_tail_recovers_control_line_before_active_log_exists() {
        let app_services = AppServices::default();
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};

        let root = tempfile::tempdir().unwrap();
        let log_path = root.path().join("dsh-web.log");
        let pid_path = root.path().join(".harness.pid");
        let pid = 424244;
        let port = 41234;
        let expected = "http://127.0.0.1:41234/?token=sidecar-before-rebuild";
        let control_line = format!("dsh web: {expected}\n");
        super::super::super::daemon::write_marker(
            &pid_path,
            &super::super::super::daemon::HarnessMarker {
                pid,
                port,
                requested_port: Some(port),
                launch_url: None,
            },
        )
        .unwrap();
        struct StopTailOnDrop(Arc<AtomicBool>);
        impl Drop for StopTailOnDrop {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let generation: super::super::super::instances::LaunchUrl = Arc::new(Mutex::new(None));
        let progress = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let alive = Arc::new(AtomicBool::new(true));
        let stop_tail = StopTailOnDrop(alive.clone());
        let stdout_alive = alive.clone();
        let stdout_generation = generation.clone();
        let stdout_progress = progress.clone();
        let stdout_log = log_path.clone();
        let stdout_marker = pid_path.clone();
        let handle = thread::spawn(move || {
            tail_harness_output(
                            HarnessOutputTail {
                    log_path: stdout_log,
                    start_offset: 0,
                    pid,
                    port,
                    pid_path: stdout_marker,
                    generation: stdout_generation,
                    progress: stdout_progress,
                    source: TailSource::Stdout,
                    signature: None,
                },
                || stdout_alive.load(Ordering::SeqCst),
                app_services.workflow.clone(),
            );
        });
        // 活动日志始终不存在：尾随器停留在首次打开重试中，此时旁路已发布 URL。
        thread::sleep(Duration::from_millis(150));
        assert!(generation.lock().unwrap().is_none());
        fs::write(super::super::detached_control_log_path(&log_path), &control_line).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let captured = generation
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|(_, url)| url == expected);
            let persisted = super::super::super::daemon::read_marker(&pid_path)
                .and_then(|marker| marker.launch_url);
            if captured && persisted.as_deref() == Some(expected) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "sidecar-before-rebuild lost the launch URL: captured={captured}, marker={persisted:?}",
            );
            thread::sleep(Duration::from_millis(10));
        }
        drop(stop_tail);
        handle.join().unwrap();
    }

    #[test]
    fn detached_output_tail_reads_stdout_url_and_stderr_signature_separately() {
        let app_services = AppServices::default();
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};

        let root = tempfile::tempdir().unwrap();
        let log_path = root.path().join("dsh-web.log");
        let stderr_log_path = super::super::detached_stderr_log_path(&log_path);
        let pid_path = root.path().join(".harness.pid");
        fs::write(&log_path, "").unwrap();
        fs::write(&stderr_log_path, "").unwrap();
        let pid = 424242;
        let port = 41234;
        super::super::super::daemon::write_marker(
            &pid_path,
            &super::super::super::daemon::HarnessMarker {
                pid,
                port,
                requested_port: Some(port),
                launch_url: None,
            },
        )
        .unwrap();
        let generation: super::super::super::instances::LaunchUrl = Arc::new(Mutex::new(None));
        let progress = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let (sender, receiver) = mpsc::channel();
        let alive = Arc::new(AtomicBool::new(true));

        let stdout_alive = alive.clone();
        let stdout_generation = generation.clone();
        let stdout_progress = progress.clone();
        let stdout_log = log_path.clone();
        let stdout_marker = pid_path.clone();
        let stdout_workflow = app_services.workflow.clone();
        let stdout_handle = thread::spawn(move || {
            tail_harness_output(
                            HarnessOutputTail {
                    log_path: stdout_log,
                    start_offset: 0,
                    pid,
                    port,
                    pid_path: stdout_marker,
                    generation: stdout_generation,
                    progress: stdout_progress,
                    source: TailSource::Stdout,
                    signature: None,
                },
                || stdout_alive.load(Ordering::SeqCst),
                stdout_workflow,
            );
        });

        let stderr_alive = alive.clone();
        let stderr_generation = generation.clone();
        let stderr_progress = progress.clone();
        let stderr_log = stderr_log_path.clone();
        let stderr_marker = pid_path.clone();
        let stderr_workflow = app_services.workflow.clone();
        let stderr_handle = thread::spawn(move || {
            tail_harness_output(
                            HarnessOutputTail {
                    log_path: stderr_log,
                    start_offset: 0,
                    pid,
                    port,
                    pid_path: stderr_marker,
                    generation: stderr_generation,
                    progress: stderr_progress,
                    source: TailSource::Stderr,
                    signature: Some(sender),
                },
                || stderr_alive.load(Ordering::SeqCst),
                stderr_workflow,
            );
        });

        let mut append_err = std::fs::OpenOptions::new()
            .append(true)
            .open(&stderr_log_path)
            .unwrap();
        append_err
            .write_all(b"dsh web: http://127.0.0.1:41234/?token=stderr\n")
            .unwrap();
        append_err.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while progress.load(Ordering::Relaxed) < 1 {
            assert!(Instant::now() < deadline, "stderr line was not processed");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            generation.lock().unwrap().is_none(),
            "stderr must not define the launch URL"
        );
        assert!(
            super::super::super::daemon::read_marker(&pid_path)
                .and_then(|marker| marker.launch_url)
                .is_none()
        );

        let mut append = std::fs::OpenOptions::new()
            .append(true)
            .open(&log_path)
            .unwrap();
        append
            .write_all(b"booting\ndsh web: http://127.0.0.1:41234/?to")
            .unwrap();
        append.flush().unwrap();
        thread::sleep(Duration::from_millis(80));
        let expected = "http://127.0.0.1:41234/?token=fresh";
        assert!(
            generation.lock().unwrap().is_none(),
            "an incomplete line must not be parsed before its newline arrives"
        );
        append.write_all(b"ken=fresh\n").unwrap();
        append.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if generation
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|(_, url)| url == expected)
            {
                break;
            }
            assert!(Instant::now() < deadline, "launch URL was not captured");
            thread::sleep(Duration::from_millis(10));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if super::super::super::daemon::read_marker(&pid_path)
                .and_then(|marker| marker.launch_url)
                .as_deref()
                == Some(expected)
            {
                break;
            }
            assert!(Instant::now() < deadline, "launch URL was not persisted");
            thread::sleep(Duration::from_millis(10));
        }

        append_err
            .write_all(b"duplicate loader entry id: fixture\n")
            .unwrap();
        append_err.flush().unwrap();
        assert_eq!(receiver.recv_timeout(Duration::from_secs(5)), Ok(true));
        alive.store(false, Ordering::SeqCst);
        stdout_handle.join().unwrap();
        stderr_handle.join().unwrap();
        assert!(progress.load(Ordering::Relaxed) >= 4);
        assert_eq!(receiver.recv_timeout(Duration::from_secs(5)), Ok(false));
    }

    #[test]
    fn detached_output_tail_retries_missing_log_from_the_recreated_file_start() {
        let app_services = AppServices::default();
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};

        let root = tempfile::tempdir().unwrap();
        let log_path = root.path().join("dsh-web.log");
        let pid = 424242;
        let port = 41234;
        let generation: super::super::super::instances::LaunchUrl = Arc::new(Mutex::new(None));
        let progress = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let alive = Arc::new(AtomicBool::new(true));
        let tail_alive = alive.clone();
        let tail_generation = generation.clone();
        let tail_progress = progress.clone();
        let tail_log = log_path.clone();
        let handle = thread::spawn(move || {
            tail_harness_output(
                            HarnessOutputTail {
                    log_path: tail_log,
                    start_offset: 4096,
                    pid,
                    port,
                    pid_path: root.path().join(".harness.pid"),
                    generation: tail_generation,
                    progress: tail_progress,
                    source: TailSource::Stdout,
                    signature: None,
                },
                || tail_alive.load(Ordering::SeqCst),
                app_services.workflow.clone(),
            );
        });
        thread::sleep(Duration::from_millis(80));
        let url = "http://127.0.0.1:41234/?token=recreated";
        fs::write(&log_path, format!("dsh web: {url}\n")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if generation
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|(_, captured)| captured == url)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "tail gave up while the rotated log was being recreated"
            );
            thread::sleep(Duration::from_millis(10));
        }
        alive.store(false, Ordering::SeqCst);
        handle.join().unwrap();
        assert!(progress.load(Ordering::Relaxed) >= 1);
    }

    #[cfg(unix)]
    #[test]
    fn detached_output_tail_recovers_intermediate_backups_across_multiple_rotations() {
        let app_services = AppServices::default();
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};

        let root = tempfile::tempdir().unwrap();
        let log_path = root.path().join("dsh-web.log");
        fs::write(&log_path, "boot generation 0\n").unwrap();
        let pid = 424242;
        let port = 41234;
        let generation: super::super::super::instances::LaunchUrl = Arc::new(Mutex::new(None));
        let progress = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let running = Arc::new(AtomicBool::new(true));
        let first_alive = Arc::new(AtomicBool::new(true));
        let (paused_tx, paused_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel::<()>();
        let (signature, _receiver) = mpsc::channel();
        let tail_log = log_path.clone();
        let tail_marker = root.path().join(".harness.pid");
        let tail_generation = generation.clone();
        let tail_progress = progress.clone();
        let tail_running = running.clone();
        let tail_first_alive = first_alive.clone();
        let handle = thread::spawn(move || {
            tail_harness_output(
                            HarnessOutputTail {
                    log_path: tail_log,
                    start_offset: 0,
                    pid,
                    port,
                    pid_path: tail_marker,
                    generation: tail_generation,
                    progress: tail_progress,
                    source: TailSource::Stdout,
                    signature: Some(signature),
                },
                || {
                    if tail_first_alive.swap(false, Ordering::SeqCst) {
                        let _ = paused_tx.send(());
                        let _ = resume_rx.recv_timeout(Duration::from_secs(10));
                    }
                    tail_running.load(Ordering::SeqCst)
                },
                app_services.workflow.clone(),
            );
        });

        paused_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("tail should pause after draining generation 0");
        let backup1 = root.path().join("dsh-web.log.1");
        let backup2 = root.path().join("dsh-web.log.2");
        fs::rename(&log_path, &backup1).unwrap();
        let expected = format!("http://127.0.0.1:{port}/?token=rotated");
        fs::write(&log_path, format!("booting\ndsh web: {expected}\n")).unwrap();
        fs::rename(&backup1, &backup2).unwrap();
        fs::rename(&log_path, &backup1).unwrap();
        fs::write(&log_path, "booting generation 2\n").unwrap();
        resume_tx.send(()).unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if generation
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|(_, url)| url == &expected)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "launch URL in the intermediate backup was skipped"
            );
            thread::sleep(Duration::from_millis(10));
        }
        running.store(false, Ordering::SeqCst);
        handle.join().unwrap();
        assert!(progress.load(Ordering::Relaxed) >= 4);
    }

    #[test]
    fn clear_epochs_are_per_path_and_only_advance_for_truncated_streams() {
        let app_services = AppServices::default();
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first.log");
        let second = root.path().join("second.log");
        let untouched = root.path().join("untouched.log");
        let first_before = super::super::service_log_clear_epoch(&app_services.workflow, &first);
        let second_before = super::super::service_log_clear_epoch(&app_services.workflow, &second);
        let untouched_before = super::super::service_log_clear_epoch(&app_services.workflow, &untouched);

        let failed = super::super::with_exclusive_service_log_clear(&app_services.workflow,
            &[first.as_path(), second.as_path()],
            |cleared| {
                cleared[0] = true;
                Err::<(), String>("SERVICE_LOG_CLEAR_FAILED: second stream".to_string())
            },
        );
        assert!(failed.is_err());
        assert_eq!(super::super::service_log_clear_epoch(&app_services.workflow, &first),
            first_before + 1);
        assert_eq!(super::super::service_log_clear_epoch(&app_services.workflow, &second), second_before);

        super::super::with_exclusive_service_log_clear(&app_services.workflow, &[untouched.as_path(),
            second.as_path()], |_| {
            Ok::<(), String>(())
        })
        .unwrap();
        assert_eq!(
            super::super::service_log_clear_epoch(&app_services.workflow, &untouched),
            untouched_before
        );
        assert_eq!(super::super::service_log_clear_epoch(&app_services.workflow, &second), second_before);
        assert_eq!(super::super::service_log_clear_epoch(&app_services.workflow, &first),
            first_before + 1);
    }
}
