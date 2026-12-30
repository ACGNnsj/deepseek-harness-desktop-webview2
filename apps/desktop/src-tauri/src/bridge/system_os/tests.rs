use super::logs::{
    STDERR_LOG_HEADER, clear_service_log_files, detached_stderr_log_path, format_env_info,
    is_frontend_log_line, read_service_log_lines, read_service_log_tail, read_tail, tail_bytes,
};
use super::navigation::{
    copy_login_link_for_window, ensure_local_login_document, local_document_allowed,
    open_in_app_source_allowed,
};
use crate::desktop::window::{
    RemoteShellState, remote_shell_state, set_remote_shell, set_remote_shell_if_current,
};
use crate::desktop::window_session::WindowRegistry;
use tauri::Manager;

#[test]
fn login_link_command_rejects_remote_documents() {
    assert!(local_document_allowed(false).is_ok());
    assert!(
        local_document_allowed(true)
            .unwrap_err()
            .starts_with("LOGIN_LINK_LOCAL_ONLY")
    );
}

#[tokio::test]
async fn login_link_delivery_rejects_remote_document_windows() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    let handle = app.handle().clone();
    crate::bridge::bindings::mount_events(&handle);
    assert!(ensure_local_login_document(&handle, "main").is_ok());
    set_remote_shell(
        &handle,
        "main",
        Some(RemoteShellState {
            machine_id: "remote-machine".into(),
            trusted_origin: "http://127.0.0.1:4100".into(),
        }),
    );
    assert!(
        ensure_local_login_document(&handle, "main")
            .unwrap_err()
            .starts_with("LOGIN_LINK_LOCAL_ONLY")
    );
    assert!(
        copy_login_link_for_window(&handle, "main")
            .await
            .unwrap_err()
            .starts_with("LOGIN_LINK_LOCAL_ONLY")
    );
    set_remote_shell(&handle, "main", None);
    assert!(ensure_local_login_document(&handle, "main").is_ok());
    let registry = handle.state::<WindowRegistry>();
    assert!(registry.get("main").is_some());
    registry.destroy("main").expect("session should exist");
    set_remote_shell(&handle, "main", None);
    assert!(registry.get("main").is_none());
    assert!(remote_shell_state(&handle, "main").is_none());
}

#[test]
fn stale_session_cannot_write_replacement_remote_shell_state() {
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    let handle = app.handle().clone();
    crate::bridge::bindings::mount_events(&handle);
    set_remote_shell(
        &handle,
        "main",
        Some(RemoteShellState {
            machine_id: "old".into(),
            trusted_origin: "http://127.0.0.1:4100".into(),
        }),
    );
    let registry = handle.state::<WindowRegistry>();
    let old_id = registry.get("main").unwrap().id;
    registry.destroy("main").expect("session should exist");
    set_remote_shell(
        &handle,
        "main",
        Some(RemoteShellState {
            machine_id: "new".into(),
            trusted_origin: "http://127.0.0.1:4200".into(),
        }),
    );
    let replacement = registry.get("main").unwrap();
    assert_ne!(replacement.id, old_id);
    replacement
        .state
        .lock()
        .unwrap()
        .restart
        .begin(
            "profile-a".into(),
            tauri::Url::parse("http://127.0.0.1:3080/").unwrap(),
        );

    assert!(!set_remote_shell_if_current(&handle, "main", old_id, None));
    assert!(!set_remote_shell_if_current(
        &handle,
        "main",
        old_id,
        Some(RemoteShellState {
            machine_id: "stale".into(),
            trusted_origin: "http://127.0.0.1:4300".into(),
        }),
    ));
    let current = remote_shell_state(&handle, "main").unwrap();
    assert_eq!(current.machine_id, "new");
    assert_eq!(current.trusted_origin, "http://127.0.0.1:4200");
    {
        let mut state = replacement.state.lock().unwrap();
        assert!(state.restart.get("profile-a").is_some());
    }

    assert!(set_remote_shell_if_current(&handle, "main", replacement.id, None));
    assert!(remote_shell_state(&handle, "main").is_none());
    {
        let mut state = replacement.state.lock().unwrap();
        assert!(state.restart.get("profile-a").is_none());
    }
}

#[test]
fn log_tail_filters_frontend_before_selecting_last_lines() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root =
        std::env::temp_dir().join(format!("dsh-shell-log-tail-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let path = root.join("desktop.log");
    std::fs::write(
        &path,
        "INFO dsh: first\r\nINFO frontend: noisy\r\nWARN dsh: 中文\nINFO frontend: last\n",
    )
    .unwrap();
    assert_eq!(
        read_tail(&path, 2, true),
        "INFO dsh: first\nWARN dsh: 中文"
    );
    assert_eq!(
        read_tail(&path, 2, false),
        "WARN dsh: 中文\nINFO frontend: last"
    );
    assert_eq!(read_tail(&path, 0, true), "");
    assert_eq!(read_tail(&root.join("missing"), 100, false), "");
    assert_eq!(read_tail(&root, 100, true), "");
    std::fs::write(&path, [b'b', b'o', b'o', b't', b'\n', 0xff, b'\n', b'r', b'e', b'a', b'd', b'y', b'\n']).unwrap();
    let tolerant = read_tail(&path, 100, false);
    assert!(tolerant.contains("boot"));
    assert!(tolerant.contains("ready"));
    assert_eq!(tolerant.lines().count(), 3);
    let mut big = String::new();
    for i in 0..5000 {
        big.push_str(&format!("INFO dsh: line-{i}\n"));
        if i % 10 == 0 {
            big.push_str("INFO frontend: noise\n");
        }
    }
    std::fs::write(&path, &big).unwrap();
    assert_eq!(read_tail(&path, 3, false), "INFO dsh: line-4997\nINFO dsh: line-4998\nINFO dsh: line-4999");
    assert_eq!(read_tail(&path, 2, true), "INFO dsh: line-4998\nINFO dsh: line-4999");
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn env_info_carries_profile_and_plugins() {
    let text = format_env_info(
        "0.19.0",
        Some("0.1.7-rc.2"),
        "24.19.0",
        "windows",
        "x86_64",
        "web",
        &[
            "dshmarket@0.22.1".to_string(),
            "@scope/tool@1.2.3".to_string(),
        ],
    );
    assert_eq!(
        text,
        "app: 0.19.0\ndsh: 0.1.7-rc.2\nnode: 24.19.0\nos: windows (x86_64)\nprofile: web\nplugins: 2 installed\n  - dshmarket@0.22.1\n  - @scope/tool@1.2.3"
    );
}

#[test]
fn env_info_omits_dsh_line_when_version_unknown() {
    let text = format_env_info("0.19.0", None, "24.19.0", "linux", "aarch64", "tauri", &[]);
    assert_eq!(
        text,
        "app: 0.19.0\nnode: 24.19.0\nos: linux (aarch64)\nprofile: tauri\nplugins: 0 installed"
    );
    assert!(!text.contains("dsh:"));
}

#[test]
fn env_info_empty_plugin_list_is_just_a_count() {
    let text = format_env_info(
        "1.0.0",
        Some("0.1.7"),
        "22.19.0",
        "macos",
        "aarch64",
        "web",
        &[],
    );
    // 计数行自身已表达「没有插件」，不再补 `(none)` 之类的占位行
    assert!(text.ends_with("plugins: 0 installed"));
    assert!(!text.contains("(none)"));
}

#[test]
fn env_info_keeps_plugin_without_version_readable() {
    // 版本解析失败时只留包名，不能出现 `name@` 这种看起来被截断的形态
    let text = format_env_info(
        "1.0.0",
        Some("0.1.7"),
        "22.19.0",
        "windows",
        "x86_64",
        "web",
        &["dsh-broken".to_string()],
    );
    assert!(text.contains("plugins: 1"));
    assert!(text.contains("dsh-broken"));
    assert!(!text.contains("dsh-broken@"));
}

#[test]
fn frontend_line_detected() {
    // tracing 文件层（desktop.log）与前端独立文件（desktop.frontdesk.log）两种时间戳格式都应命中
    assert!(is_frontend_log_line(
        "2024-06-01 12:00:00.123Z INFO frontend: [tag] message"
    ));
    assert!(is_frontend_log_line(
        "[2024-06-01 12:00:00.123Z] INFO frontend: message"
    ));
    assert!(is_frontend_log_line(
        "2024-06-01 12:00:00.123Z WARN frontend: something"
    ));
    assert!(is_frontend_log_line(
        "2024-06-01 12:00:00.123Z ERROR frontend: boom"
    ));
}

#[test]
fn backend_line_not_detected() {
    // 后端（dsh 等 target）不应误判为前端；消息正文里出现 "frontend" 也不应命中
    assert!(!is_frontend_log_line(
        "2024-06-01 12:00:00.123Z INFO dsh: starting server"
    ));
    assert!(!is_frontend_log_line(
        "[2024-06-01 12:00:00.123Z] INFO dsh: emit to frontend: 3"
    ));
    assert!(!is_frontend_log_line(
        "2024-06-01 12:00:00.123Z DEBUG reqwest: GET /ping"
    ));
}

#[test]
fn frontend_level_padding_and_extra_spaces() {
    // 级别可能带前导空格（`{:>5}` 或 tracing 层多空格），frontend 目标仍应命中
    assert!(is_frontend_log_line(
        "2024-06-01 12:00:00.123Z  INFO frontend: padded"
    ));
}

#[test]
fn tail_bytes_keeps_ascii_within_limit() {
    assert_eq!(tail_bytes("hello world", 5), "world");
    // 起点已落在字符边界时原样截取
    assert_eq!(tail_bytes("abc", 2), "bc");
}

#[test]
fn tail_bytes_advances_to_char_boundary() {
    // 截取起点落在 3 字节中文中间 → 回退到字符边界，不 panic 且结果 ≤ max_bytes
    assert_eq!(tail_bytes("中a", 2), "a");
    // 4 字节 emoji 同理（非边界前缀字节会连续回退）
    assert_eq!(tail_bytes("😀x", 3), "x");
    // 多字节 + 超限，回退后长度仍不超过 max_bytes
    assert_eq!(tail_bytes("中文abc", 3), "abc");
}

#[test]
fn tail_bytes_shorter_than_limit_returns_whole() {
    assert_eq!(tail_bytes("中文", 10), "中文");
    assert_eq!(tail_bytes("", 10), "");
}

#[test]
fn service_log_tail_includes_main_and_stderr_within_byte_limit() {
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("dsh-web.log");
    let stderr = detached_stderr_log_path(&log);
    std::fs::write(&log, "INFO dsh: boot\nERROR dsh: main failure\n").unwrap();
    std::fs::write(&stderr, "WARN dsh: stderr detail\n").unwrap();

    let full = read_service_log_tail(&log, 4096).unwrap();
    assert!(full.contains("INFO dsh: boot"));
    assert!(full.contains("ERROR dsh: main failure"));
    assert!(full.contains(STDERR_LOG_HEADER));
    assert!(full.contains("WARN dsh: stderr detail"));

    let limited = read_service_log_tail(&log, 64).unwrap();
    assert!(limited.len() <= 64);
    assert!(limited.contains(STDERR_LOG_HEADER));
    assert!(limited.contains("main failure"));
    assert!(limited.contains("stderr detail"));

    std::fs::remove_file(&stderr).unwrap();
    let main_only = read_service_log_tail(&log, 4096).unwrap();
    assert!(main_only.contains("main failure"));
    assert!(!main_only.contains(STDERR_LOG_HEADER));

    std::fs::write(&log, "").unwrap();
    std::fs::write(&stderr, "ERROR dsh: only stderr\n").unwrap();
    let stderr_only = read_service_log_tail(&log, 4096).unwrap();
    assert!(stderr_only.starts_with(STDERR_LOG_HEADER));
    assert!(stderr_only.contains("ERROR dsh: only stderr"));
    assert_eq!(read_service_log_tail(&log, 0).unwrap(), "");
}

#[test]
fn copied_service_logs_include_both_sources_and_clear_empties_both() {
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("dsh-web.log");
    let stderr = detached_stderr_log_path(&log);
    std::fs::write(&log, "INFO dsh: main line\n").unwrap();
    std::fs::write(&stderr, "ERROR dsh: stderr line\n").unwrap();

    let copied = read_service_log_lines(&log, 100);
    assert!(copied.contains("INFO dsh: main line"));
    assert!(copied.contains(STDERR_LOG_HEADER));
    assert!(copied.contains("ERROR dsh: stderr line"));

    clear_service_log_files(&log, tauri::test::mock_app().handle()).unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "");
    assert_eq!(std::fs::read_to_string(&stderr).unwrap(), "");
}

#[test]
fn clear_keeps_relay_control_lines_and_drops_diagnostics() {
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("dsh-web.log");
    let stderr = detached_stderr_log_path(&log);
    let url = "dsh web: http://127.0.0.1:41234/?token=retained\n";
    let duplicate = "duplicate loader entry id: fixture\n";
    std::fs::write(&log, format!("booting\n{url}more output\n")).unwrap();
    std::fs::write(&stderr, format!("warning\n{duplicate}trailing error\n")).unwrap();
    std::fs::write(crate::service::workflow::utils::detached_control_log_path(&log), url).unwrap();
    std::fs::write(crate::service::workflow::utils::detached_control_log_path(&stderr), duplicate).unwrap();

    clear_service_log_files(&log, tauri::test::mock_app().handle()).unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap(), url);
    assert_eq!(std::fs::read_to_string(&stderr).unwrap(), duplicate);

    std::fs::write(crate::service::workflow::utils::detached_control_log_path(&log), "").unwrap();
    clear_service_log_files(&log, tauri::test::mock_app().handle()).unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "");
    assert_eq!(std::fs::read_to_string(&stderr).unwrap(), duplicate);
}

#[test]
fn service_log_failures_keep_stable_prefix_and_os_cause() {
    for fail_stderr in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let log = root.path().join("dsh-web.log");
        let stderr = detached_stderr_log_path(&log);
        let failing = if fail_stderr {
            std::fs::write(&log, "main").unwrap();
            std::fs::create_dir_all(&stderr).unwrap();
            &stderr
        } else {
            std::fs::create_dir_all(&log).unwrap();
            &log
        };
        let read_cause = std::fs::read(failing).unwrap_err().to_string();
        assert_eq!(
            read_service_log_tail(&log, 1024).unwrap_err(),
            format!("SERVICE_LOG_READ_FAILED: {read_cause}")
        );
        let clear_cause = std::fs::write(failing, "").unwrap_err().to_string();
        assert_eq!(
            clear_service_log_files(&log, tauri::test::mock_app().handle()).unwrap_err(),
            format!("SERVICE_LOG_CLEAR_FAILED: {clear_cause}")
        );
        if fail_stderr {
            assert_eq!(std::fs::read_to_string(&log).unwrap(), "");
        }
    }
}

#[test]
fn open_in_app_rejects_remote_shell_even_when_shell_is_authenticated() {
    assert!(open_in_app_source_allowed(true, false));
    assert!(!open_in_app_source_allowed(false, false));
    assert!(!open_in_app_source_allowed(true, true));
}
