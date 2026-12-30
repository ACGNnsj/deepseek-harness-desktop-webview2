use crate::app_services::{ensure_services};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
#[cfg(unix)]
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use crate::config;

use super::process::{
    OwnedProcess, on_owned_process_exit_if, owned_process_pid,
};
use super::status;

/// Linux 上 Harness 脱离桌面壳独立存活：独立会话、stdio 落盘，壳退出不回收，
/// 下一次启动按标记认领仍在运行的实例，避免图形栈抖动打断正在执行的会话。
pub(crate) fn isolated_harness_enabled() -> bool {
    cfg!(target_os = "linux")
}

/// 读回持久化标记里的 `pid / 实际端口 / 可选 launch URL / 可选请求端口`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HarnessMarker {
    pub(super) pid: u32,
    pub(super) port: u16,
    pub(super) requested_port: Option<u16>,
    pub(super) launch_url: Option<String>,
}

pub(super) fn parse_marker(text: &str) -> Option<HarnessMarker> {
    let mut lines = text.lines();
    let pid = lines
        .next()?
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|pid| *pid != 0)?;
    let port = lines
        .next()?
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)?;
    let launch_url = lines
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned);
    let requested_port = match lines.next().map(str::trim) {
        Some(line) if !line.is_empty() => {
            let value = line.strip_prefix("requested=")?;
            Some(value.parse::<u16>().ok().filter(|port| *port != 0)?)
        }
        _ => None,
    };
    Some(HarnessMarker {
        pid,
        port,
        requested_port,
        launch_url,
    })
}

pub(super) fn format_marker(marker: &HarnessMarker) -> String {
    if let Some(requested_port) = marker.requested_port {
        let launch_url = marker
            .launch_url
            .as_deref()
            .filter(|url| !url.is_empty())
            .unwrap_or("");
        return format!(
            "{}\n{}\n{}\nrequested={}\n",
            marker.pid, marker.port, launch_url, requested_port
        );
    }
    match marker.launch_url.as_deref() {
        Some(url) if !url.is_empty() => format!("{}\n{}\n{}\n", marker.pid, marker.port, url),
        _ => format!("{}\n{}\n", marker.pid, marker.port),
    }
}

pub(super) fn read_marker(path: &Path) -> Option<HarnessMarker> {
    parse_marker(&fs::read_to_string(path).ok()?)
}

static MARKER_LOCK: Mutex<()> = Mutex::new(());
#[cfg(any(unix, test))]
pub(super) fn write_marker(path: &Path, marker: &HarnessMarker) -> io::Result<()> {
    let _guard = MARKER_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    write_marker_unlocked(path, marker)
}
fn write_marker_unlocked(path: &Path, marker: &HarnessMarker) -> io::Result<()> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp_name = format!(
        ".{}.tmp-{}-{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("harness-marker"),
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    );
    let temp = path.with_file_name(temp_name);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let written = (|| -> io::Result<()> {
        let mut file = options.open(&temp)?;
        file.write_all(format_marker(marker).as_bytes())?;
        file.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&temp, fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

pub(super) fn persist_marker(path: &Path, pid: u32, port: u16, requested_port: u16) {
    let _guard = MARKER_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let requested_port = Some(requested_port);
    if let Some(existing) = read_marker(path)
        && existing.pid == pid
        && existing.port == port
        && existing.requested_port == requested_port
    {
        return;
    }
    let marker = HarnessMarker {
        pid,
        port,
        requested_port,
        launch_url: None,
    };
    if let Err(error) = write_marker_unlocked(path, &marker) {
        log::warn!("HARNESS_MARKER_WRITE_FAILED: {}: {error}", path.display());
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LaunchUrlRecord {
    Recorded,
    MarkerGone,
    Retryable,
}

pub(super) fn record_launch_url(
    path: &Path,
    pid: u32,
    port: u16,
    launch_url: &str,
) -> LaunchUrlRecord {
    let _guard = MARKER_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return LaunchUrlRecord::MarkerGone,
        Err(error) => {
            log::warn!("HARNESS_MARKER_READ_FAILED: {}: {error}", path.display());
            return LaunchUrlRecord::Retryable;
        }
    };
    let Some(existing) = parse_marker(&text) else {
        return LaunchUrlRecord::MarkerGone;
    };
    if existing.pid != pid || existing.port != port {
        return LaunchUrlRecord::MarkerGone;
    }
    let launch_url = Some(launch_url.to_string());
    if existing.launch_url == launch_url {
        return LaunchUrlRecord::Recorded;
    }
    let marker = HarnessMarker {
        pid,
        port,
        requested_port: existing.requested_port,
        launch_url,
    };
    match write_marker_unlocked(path, &marker) {
        Ok(()) => LaunchUrlRecord::Recorded,
        Err(error) => {
            log::warn!("HARNESS_MARKER_WRITE_FAILED: {}: {error}", path.display());
            LaunchUrlRecord::Retryable
        }
    }
}

pub(super) fn remove_marker_for_pid(path: &Path, pid: u32) {
    let _guard = MARKER_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if read_marker(path).is_some_and(|marker| marker.pid == pid) {
        let _ = fs::remove_file(path);
    }
}

fn marker_launch_url<'a>(marker: &'a HarnessMarker, port: u16) -> Option<&'a str> {
    if marker.port != port {
        return None;
    }
    let url = marker.launch_url.as_deref()?;
    super::auth::launch_url_in(&format!("dsh web: {url}\n"), port).map(|_| url)
}

fn marker_matches_configured_port(marker: &HarnessMarker, manual_port: Option<u16>) -> bool {
    if let Some(requested_port) = marker.requested_port {
        return manual_port.unwrap_or_else(config::default_port) == requested_port;
    }
    manual_port.is_none_or(|manual_port| manual_port == marker.port)
}

#[cfg(unix)]
fn process_is_harness(pid: u32, entry: &Path, profile: &str, port: u16) -> bool {
    let Some(entry) = entry.to_str() else {
        return false;
    };
    let Ok(output) = Command::new(super::utils::resolve_system_tool("ps"))
        .args(["-ww", "-p", &pid.to_string(), "-o", "command="])
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let command_line = String::from_utf8_lossy(&output.stdout);
    super::process::is_adoptable_harness_command_line(command_line.trim(), entry, profile, port)
}

#[cfg(not(unix))]
fn process_is_harness(_pid: u32, _entry: &Path, _profile: &str, _port: u16) -> bool {
    false
}

pub(super) fn pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: 信号 0 仅检查进程是否存在，不会发送任何信号。
        if unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 {
            return true;
        }
        io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        crate::service::data_dir::process_alive(pid)
    }
}

#[cfg(target_os = "linux")]
fn process_start_identity(pid: u32) -> Option<String> {
    super::launch::harness_process_start_time(pid).ok()
}

#[cfg(not(target_os = "linux"))]
fn process_start_identity(_pid: u32) -> Option<String> {
    None
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LinuxProcessIdentity {
    Alive,
    Zombie,
    Mismatch,
    Unknown,
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_process_identity(
    stat: &str,
    expected_start: &str,
) -> LinuxProcessIdentity {
    let Some((_, tail)) = stat.rsplit_once(')') else {
        return LinuxProcessIdentity::Unknown;
    };
    let mut fields = tail.split_whitespace();
    let Some(state) = fields.next() else {
        return LinuxProcessIdentity::Unknown;
    };
    let Some(start) = fields.nth(18) else {
        return LinuxProcessIdentity::Unknown;
    };
    if start != expected_start {
        return LinuxProcessIdentity::Mismatch;
    }
    if state == "Z" || state == "X" {
        LinuxProcessIdentity::Zombie
    } else {
        LinuxProcessIdentity::Alive
    }
}

#[cfg(target_os = "linux")]
pub(super) fn linux_process_termination_identity(
    pid: u32,
    expected_start: &str,
) -> LinuxProcessIdentity {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => parse_linux_process_identity(&stat, expected_start),
        Err(_) => LinuxProcessIdentity::Unknown,
    }
}

/// 带启动时间的所有权检查：Linux 上 PID 被复用、目标已成僵尸或身份暂不可读时
/// 均不再视为存活持有者；停止路径单独区分这些状态，避免跳过仍需清理的进程组。
pub(super) fn owned_process_alive(pid: u32, expected_start: Option<&str>) -> bool {
    #[cfg(target_os = "linux")]
    if let Some(expected_start) = expected_start {
        return linux_process_termination_identity(pid, expected_start)
            == LinuxProcessIdentity::Alive;
    }
    let _ = expected_start;
    pid_alive(pid)
}

/// 认领上一次桌面壳留下的独立 Harness。只有进程命令行确属本应用同一档案与
/// 端口的服务、端口仍在监听、标记里的 launch URL 合法时才认领；其余一律拒绝，
/// 交给原有清扫/启动路径处理。
pub(crate) fn adopt_existing(
    ctx: &super::instances::ProfileCtx,
    app_handle: &crate::AppHandle,
    marker_profile: Option<&str>,
) -> bool {
    if !isolated_harness_enabled() {
        return false;
    }
    let instance = ctx.instance();
    if instance.launching.load(Ordering::SeqCst) {
        return false;
    }
    let pid_path = super::sweep::harness_pid_path(app_handle, marker_profile);
    let Some(marker) = read_marker(&pid_path) else {
        return false;
    };
    if !marker_matches_configured_port(
        &marker,
        config::get_store_dat_setting(app_handle).manual_port,
    ) {
        return false;
    }
    let port = marker.port;
    let Some(launch_url) = marker_launch_url(&marker, port) else {
        return false;
    };
    if !pid_alive(marker.pid) {
        log::debug!(
            "Detached Harness marker {} is stale (pid {} is not running)",
            pid_path.display(),
            marker.pid
        );
        return false;
    }
    if !super::utils::is_port_in_use(marker.port) {
        return false;
    }
    let profile = marker_profile
        .map(str::to_owned)
        .unwrap_or_else(|| crate::service::profile::active_profile(app_handle));
    let entry = crate::service::core::active_dsh_binary(app_handle);
    // 先固定进程身份再验命令行，提交所有权前复核：两次采样之间进程退出被
    // 复用时拒绝认领，避免把旧 marker 的 URL 登记到无关新进程上。
    let start_time = process_start_identity(marker.pid);
    if !process_is_harness(marker.pid, &entry, &profile, marker.port) {
        return false;
    }
    let Some(owned) = OwnedProcess::adopted(marker.pid, start_time.clone()) else {
        return false;
    };
    {
        let shutdown = super::instances::registration_gate()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut guard = instance
            .process
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if *shutdown || guard.is_some() || instance.launching.load(Ordering::SeqCst) {
            return false;
        }
        if process_start_identity(marker.pid) != start_time {
            log::debug!(
                "Detached Harness pid {} identity changed during adoption; refusing to adopt",
                marker.pid
            );
            return false;
        }
        *guard = Some(owned);
    }
    instance.reset_launch_url();
    {
        let generation = instance
            .launch_url
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        *generation.lock().unwrap_or_else(|error| error.into_inner()) =
            Some((marker.port, launch_url.to_string()));
    }
    ctx.set_port(marker.port);
    status::set_status(ctx, status::Status::Running);
    status::emit_status(ctx, app_handle);
    log::info!(
        "Reconnected to detached Harness process {} on port {}; keeping the running session",
        marker.pid,
        marker.port
    );
    let log_path =
        config::service_log_path_from(&config::get_base_dir(app_handle), marker_profile);
    let start_offset = fs::metadata(&log_path).map_or(0, |meta| meta.len());
    let stderr_log_path = super::utils::detached_stderr_log_path(&log_path);
    let stderr_start_offset = fs::metadata(&stderr_log_path).map_or(0, |meta| meta.len());
    let _ = super::utils::spawn_detached_output_reader(
        ctx,
        &ensure_services(app_handle).workflow,
        log_path,
        start_offset,
        stderr_log_path,
        stderr_start_offset,
        marker.pid,
        marker.port,
        pid_path.clone(),
        start_time.clone(),
    );
    spawn_adopted_monitor(
        app_handle.clone(),
        super::instances::ProfileCtx::for_profile(profile),
        pid_path,
        marker.pid,
        start_time,
    );
    true
}

fn spawn_adopted_monitor(
    app_handle: crate::AppHandle,
    monitor_ctx: super::instances::ProfileCtx,
    pid_path: std::path::PathBuf,
    pid: u32,
    start_time: Option<String>,
) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let still_owned = owned_process_pid(&monitor_ctx) == Some(pid)
                && owned_process_alive(pid, start_time.as_deref());
            if !still_owned {
                break;
            }
        }
        on_owned_process_exit_if(
            &monitor_ctx,
            |owned| owned.matches_identity(pid, start_time.as_deref()),
            |owned| remove_marker_for_pid(&pid_path, owned.pid),
            |_| None,
            |payload| {
                status::emit_status(&monitor_ctx, &app_handle);
                monitor_ctx.emit_event(&app_handle, crate::bridge::events::HarnessProcessExited(payload));
            },
        );
    });
}

/// 壳正常退出时才回收 Harness；Linux 下 Electron/窗口意外结束、系统终止桌面
/// 会话属于基础设施层故障，Harness 作为独立会话继续运行，等下一次桌面启动认领。
pub(crate) fn should_stop_on_exit(explicit_requested: bool) -> bool {
    !isolated_harness_enabled() || explicit_requested
}

/// 窗口被销毁时，Linux 上只有壳自己发起的退出才回收 Harness；Electron/图形层
/// 意外丢失窗口时把 Harness 留给下一次启动认领。
pub(crate) fn should_stop_on_window_destroyed(explicit_requested: bool) -> bool {
    !isolated_harness_enabled() || explicit_requested
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_round_trips_old_two_line_and_new_url_format() {
        let old = parse_marker("1234\n3080\n").unwrap();
        assert_eq!(
            old,
            HarnessMarker {
                pid: 1234,
                port: 3080,
                requested_port: None,
                launch_url: None,
            }
        );
        let previous = parse_marker("4321\n3081\nhttp://127.0.0.1:3081/?token=tid\n").unwrap();
        assert_eq!(previous.pid, 4321);
        assert_eq!(previous.port, 3081);
        assert_eq!(previous.requested_port, None);
        assert_eq!(
            previous.launch_url.as_deref(),
            Some("http://127.0.0.1:3081/?token=tid")
        );
        assert_eq!(
            format_marker(&previous),
            "4321\n3081\nhttp://127.0.0.1:3081/?token=tid\n"
        );
        assert_eq!(format_marker(&old), "1234\n3080\n");

        let requested = HarnessMarker {
            pid: 4321,
            port: 3082,
            requested_port: Some(3081),
            launch_url: Some("http://127.0.0.1:3082/?token=tid".to_string()),
        };
        let serialized = "4321\n3082\nhttp://127.0.0.1:3082/?token=tid\nrequested=3081\n";
        assert_eq!(format_marker(&requested), serialized);
        assert_eq!(parse_marker(serialized), Some(requested));
        let without_url = HarnessMarker {
            pid: 4321,
            port: 3082,
            requested_port: Some(3081),
            launch_url: None,
        };
        assert_eq!(
            format_marker(&without_url),
            "4321\n3082\n\nrequested=3081\n"
        );
        assert_eq!(
            parse_marker("4321\n3082\n\nrequested=3081\n"),
            Some(without_url)
        );
        assert!(parse_marker("4321\n3082\n\nrequested=0\n").is_none());
        assert!(parse_marker("4321\n3082\n\nrequested=bad\n").is_none());
        assert!(parse_marker("not-a-pid\n3080\n").is_none());
        assert!(parse_marker("0\n3080\n").is_none());
        assert!(parse_marker("1234\n").is_none());
    }

    #[test]
    fn adoption_compares_requested_port_instead_of_auto_avoided_actual_port() {
        let default = config::default_port();
        let detached = HarnessMarker {
            pid: 9,
            port: default + 1,
            requested_port: Some(default),
            launch_url: Some(format!("http://127.0.0.1:{}/?token=fresh", default + 1)),
        };
        assert!(marker_matches_configured_port(&detached, None));
        assert!(marker_matches_configured_port(&detached, Some(default)));
        assert!(!marker_matches_configured_port(
            &detached,
            Some(default + 1)
        ));

        let manual = HarnessMarker {
            pid: 9,
            port: default + 2,
            requested_port: Some(default + 1),
            launch_url: None,
        };
        assert!(marker_matches_configured_port(&manual, Some(default + 1)));
        assert!(!marker_matches_configured_port(&manual, Some(default + 2)));
        assert!(!marker_matches_configured_port(&manual, None));

        let legacy = HarnessMarker {
            pid: 9,
            port: default + 2,
            requested_port: None,
            launch_url: None,
        };
        assert!(marker_matches_configured_port(&legacy, None));
        assert!(marker_matches_configured_port(&legacy, Some(default + 2)));
        assert!(!marker_matches_configured_port(
            &legacy,
            Some(default + 1)
        ));
    }

    #[test]
    fn adopted_url_must_match_the_configured_host_and_port() {
        let marker = parse_marker("9\n3080\nhttp://127.0.0.1:3080/?token=fresh\n").unwrap();
        assert_eq!(
            marker_launch_url(&marker, 3080),
            Some("http://127.0.0.1:3080/?token=fresh")
        );
        assert_eq!(marker_launch_url(&marker, 3081), None);
        let wrong_host = parse_marker("9\n3080\nhttp://192.168.1.2:3080/?token=fresh\n").unwrap();
        assert_eq!(marker_launch_url(&wrong_host, 3080), None);
        let tokenless = parse_marker("9\n3080\nhttp://127.0.0.1:3080/\n").unwrap();
        assert_eq!(marker_launch_url(&tokenless, 3080), None);
        let old = parse_marker("9\n3080\n").unwrap();
        assert_eq!(marker_launch_url(&old, 3080), None);
    }

    #[test]
    fn marker_write_round_trips_and_never_recreates_a_removed_marker() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("profiles/desktop/.harness.pid");
        write_marker(
            &path,
            &HarnessMarker {
                pid: 77,
                port: 3080,
                requested_port: Some(3080),
                launch_url: None,
            },
        )
        .unwrap();
        persist_marker(&path, 77, 3080, 3080);
        assert_eq!(read_marker(&path).unwrap().launch_url, None);
        assert_eq!(
            record_launch_url(&path, 77, 3080, "http://127.0.0.1:3080/?token=abc"),
            LaunchUrlRecord::Recorded
        );
        let recorded = read_marker(&path).unwrap();
        assert_eq!(recorded.requested_port, Some(3080));
        assert_eq!(
            recorded.launch_url.as_deref(),
            Some("http://127.0.0.1:3080/?token=abc")
        );
        persist_marker(&path, 77, 3080, 3080);
        assert!(
            read_marker(&path).unwrap().launch_url.is_some(),
            "persisting the same pid/port must keep the captured launch URL"
        );
        assert_eq!(
            record_launch_url(&path, 78, 3080, "http://127.0.0.1:3080/?token=other"),
            LaunchUrlRecord::MarkerGone
        );
        assert_eq!(
            read_marker(&path).unwrap().pid,
            77,
            "another process must not overwrite this marker"
        );
        remove_marker_for_pid(&path, 78);
        assert!(path.exists());
        remove_marker_for_pid(&path, 77);
        assert!(!path.exists());
        assert_eq!(
            record_launch_url(&path, 77, 3080, "http://127.0.0.1:3080/?token=abc"),
            LaunchUrlRecord::MarkerGone
        );
        assert!(
            !path.exists(),
            "a late output line must not recreate a stopped marker"
        );
    }

    #[test]
    fn linux_process_identity_distinguishes_zombies_mismatches_and_unknown_stats() {
        let stat = |state: &str, start: &str| {
            format!(
                "1234 (node) {state} 1 1234 1234 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 1 0 {start} 0 0\n"
            )
        };
        assert_eq!(
            parse_linux_process_identity(&stat("R", "98765"), "98765"),
            LinuxProcessIdentity::Alive
        );
        assert_eq!(
            parse_linux_process_identity(&stat("S", "98765"), "98765"),
            LinuxProcessIdentity::Alive
        );
        assert_eq!(
            parse_linux_process_identity(&stat("Z", "98765"), "98765"),
            LinuxProcessIdentity::Zombie
        );
        assert_eq!(
            parse_linux_process_identity(&stat("X", "98765"), "98765"),
            LinuxProcessIdentity::Zombie
        );
        assert_eq!(
            parse_linux_process_identity(&stat("R", "11111"), "98765"),
            LinuxProcessIdentity::Mismatch
        );
        assert_eq!(
            parse_linux_process_identity(&stat("Z", "11111"), "98765"),
            LinuxProcessIdentity::Mismatch
        );
        assert_eq!(
            parse_linux_process_identity("malformed", "98765"),
            LinuxProcessIdentity::Unknown
        );
        assert_eq!(
            parse_linux_process_identity("1234 (node) R 1 1234", "98765"),
            LinuxProcessIdentity::Unknown
        );
    }

    #[test]
    fn exit_cleanup_only_skips_unexpected_ui_exit_on_linux() {
        assert_eq!(should_stop_on_exit(false), !cfg!(target_os = "linux"));
        assert!(should_stop_on_exit(true));
        assert_eq!(
            should_stop_on_window_destroyed(false),
            !cfg!(target_os = "linux")
        );
        assert!(should_stop_on_window_destroyed(true));
    }
}
