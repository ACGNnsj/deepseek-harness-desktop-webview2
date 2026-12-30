//! 前端日志透传、服务日志读取/清空与报障日志汇总。

use crate::bridge::error::IpcError;
use crate::app_services::ensure_services;
use crate::config;
use crate::logger;
use crate::service::{core, plugin};
use crate::AppHandle;

/// 前端日志透传：前端 `console.*` 劫持经此命令落盘到 `desktop.frontdesk.log`
/// （与持有后端 + `dsh` target 的 `desktop.log` 分离），见 `logger/mod.rs`。
#[tauri::command]
#[specta::specta]
pub fn log_frontend(level: String, target: String, message: String) {
    let lvl = logger::FrontendLevel::from_str(&level);
    logger::log_frontend(lvl, &target, &message);
}

#[derive(serde::Deserialize, specta::Type)]
pub struct FrontendLogEntry {
    level: String,
    target: String,
    message: String,
}

/// 批量版本：前端已按 120ms 窗口合并，一次 IPC 落一批。
#[tauri::command]
#[specta::specta]
pub fn log_frontend_batch(entries: Vec<FrontendLogEntry>) {
    let entries: Vec<_> = entries
        .into_iter()
        .map(|entry| {
            (
                logger::FrontendLevel::from_str(&entry.level),
                entry.target,
                entry.message,
            )
        })
        .collect();
    logger::log_frontend_batch(&entries);
}

/// 按字节上限取 `s` 的尾部，并在裁剪起点回退到 UTF-8 字符边界。
///
/// 日志必然包含中文/ANSI 等多字节字符，直接用
/// `&s[s.len() - max_bytes..]` 在起点落在字符中间时会 panic
/// （`byte index ... is not a char boundary`），此实现保证安全。
pub(super) fn tail_bytes(s: &str, max_bytes: usize) -> &str {
    let start = s.len().saturating_sub(max_bytes);
    let mut i = start;
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    &s[i..]
}

fn read_file_tail_bytes(path: &std::path::Path, max_bytes: usize) -> Result<String, String> {
    use std::io::{Read, Seek, SeekFrom};

    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(error) => return Err(error.to_string()),
    };
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    let max_u64 = max_bytes as u64;
    if len > max_u64 {
        file.seek(SeekFrom::End(-(max_u64 as i64)))
            .map_err(|e| e.to_string())?;
    }
    let mut buf = Vec::with_capacity(len.min(max_u64) as usize);
    file.take(max_u64)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    let mut start = 0;
    while start < buf.len() && (buf[start] & 0b1100_0000) == 0b1000_0000 {
        start += 1;
    }
    Ok(String::from_utf8_lossy(&buf[start..]).into_owned())
}

pub(super) const STDERR_LOG_HEADER: &str = "[Harness stderr]";

pub(super) fn detached_stderr_log_path(log_path: &std::path::Path) -> std::path::PathBuf {
    crate::service::workflow::utils::detached_stderr_log_path(log_path)
}

fn merge_service_log_tails(main: &str, stderr: &str, max_bytes: usize) -> String {
    if max_bytes == 0 {
        return String::default();
    }
    if stderr.trim().is_empty() {
        return tail_bytes(main, max_bytes).to_owned();
    }
    let header_len = STDERR_LOG_HEADER.len() + 1;
    if max_bytes <= header_len {
        return tail_bytes(stderr, max_bytes).to_owned();
    }
    let main = if main.trim().is_empty() { "" } else { main };
    if main.is_empty() {
        let budget = max_bytes - header_len;
        return format!("{STDERR_LOG_HEADER}\n{}", tail_bytes(stderr, budget));
    }
    let content_budget = max_bytes - header_len - 1;
    let main_tail = tail_bytes(main, content_budget / 2);
    let stderr_budget = content_budget.saturating_sub(main_tail.len());
    let stderr_tail = tail_bytes(stderr, stderr_budget);
    format!("{main_tail}\n{STDERR_LOG_HEADER}\n{stderr_tail}")
}

pub(super) fn read_service_log_tail(
    log_path: &std::path::Path,
    max_bytes: usize,
) -> Result<String, String> {
    let main = read_file_tail_bytes(log_path, max_bytes)
        .map_err(|error| format!("SERVICE_LOG_READ_FAILED: {error}"))?;
    let stderr = read_file_tail_bytes(&detached_stderr_log_path(log_path), max_bytes)
        .map_err(|error| format!("SERVICE_LOG_READ_FAILED: {error}"))?;
    Ok(merge_service_log_tails(&main, &stderr, max_bytes))
}

pub(super) fn read_service_log_lines(log_path: &std::path::Path, max_lines: usize) -> String {
    let main = read_tail(log_path, max_lines, false);
    let stderr = read_tail(&detached_stderr_log_path(log_path), max_lines, false);
    if stderr.trim().is_empty() {
        main
    } else if main.trim().is_empty() {
        format!("{STDERR_LOG_HEADER}\n{stderr}")
    } else {
        format!("{main}\n{STDERR_LOG_HEADER}\n{stderr}")
    }
}

fn restore_service_log_controls(
    log_path: &std::path::Path,
    control_path: &std::path::Path,
) -> Result<(), String> {
    let controls = match std::fs::read(control_path) {
        Ok(controls) => controls,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("SERVICE_LOG_CLEAR_FAILED: {error}")),
    };
    if controls.is_empty() {
        return Ok(());
    }
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(log_path)
        .map_err(|error| format!("SERVICE_LOG_CLEAR_FAILED: {error}"))?;
    file.write_all(&controls)
        .map_err(|error| format!("SERVICE_LOG_CLEAR_FAILED: {error}"))
}

pub(super) fn clear_service_log_files<R: tauri::Runtime>(
    log_path: &std::path::Path,
    app_handle: &crate::AppHandle<R>,
) -> Result<(), String> {
    let stderr_log_path = detached_stderr_log_path(log_path);
    let main_control_path = crate::service::workflow::utils::detached_control_log_path(log_path);
    let stderr_control_path =
        crate::service::workflow::utils::detached_control_log_path(&stderr_log_path);
    crate::service::workflow::utils::with_exclusive_service_log_clear(&
        ensure_services(app_handle).workflow,
        &[log_path, stderr_log_path.as_path()],
        |cleared| {
            std::fs::write(log_path, "")
                .map_err(|error| format!("SERVICE_LOG_CLEAR_FAILED: {error}"))?;
            cleared[0] = true;
            restore_service_log_controls(log_path, &main_control_path)?;
            std::fs::write(&stderr_log_path, "")
                .map_err(|error| format!("SERVICE_LOG_CLEAR_FAILED: {error}"))?;
            cleared[1] = true;
            restore_service_log_controls(&stderr_log_path, &stderr_control_path)
        },
    )
}

#[tauri::command]
#[specta::specta]
pub async fn read_service_logs(
    window: crate::Window,
    app_handle: AppHandle,
    max_bytes: Option<usize>,
) -> Result<String, IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    let log_path = config::get_service_log_path(&app_handle, Some(ctx.profile()));
    let max_bytes = max_bytes.unwrap_or(64 * 1024);
    tauri::async_runtime::spawn_blocking(move || read_service_log_tail(&log_path, max_bytes))
        .await
        .map_err(|e| e.to_string())?
        .map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn clear_service_logs(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<(), IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    let log_path = config::get_service_log_path(&app_handle, Some(ctx.profile()));
    let clear_app = app_handle.clone();
    tauri::async_runtime::spawn_blocking(move || clear_service_log_files(&log_path, &clear_app))
    .await
    .map_err(|e| e.to_string())?
    .map_err(IpcError::from_legacy)
}

/// 拼装「复制日志」的环境信息段（纯函数，便于单测锁定报障格式）。
///
/// 报障时最常缺的就是「当前档案」与「装了哪些插件、什么版本」：插件问题几乎都
/// 与档案内的插件组合相关，没有这两项只能反复向用户追问。因此这里在原有的
/// app/dsh/node/os 之外补 `profile` 与 `plugins` 两块。
///
/// `dsh_version` 缺失（核心未安装）时整行省略：`dsh: -` 会让用户误以为核心在
/// 但版本不明。插件为 0 时只留 `plugins: 0 installed` 一行：计数本身已说明没有插件，
/// 再补 `(none)` 反而与「读取失败」一样无法区分，徒增噪音。
pub(super) fn format_env_info(
    app_version: &str,
    dsh_version: Option<&str>,
    node_version: &str,
    os: &str,
    arch: &str,
    profile: &str,
    plugins: &[String],
) -> String {
    let mut lines = vec![format!("app: {app_version}")];
    if let Some(version) = dsh_version {
        lines.push(format!("dsh: {version}"));
    }
    lines.push(format!("node: {node_version}"));
    lines.push(format!("os: {os} ({arch})"));
    lines.push(format!("profile: {profile}"));
    lines.push(format!("plugins: {} installed", plugins.len()));
    lines.extend(plugins.iter().map(|p| format!("  - {p}")));
    lines.join("\n")
}

#[tauri::command]
#[specta::specta]
pub async fn read_run_logs(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<String, IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    const MAX_LINES: usize = 100;
    // 前端日志量大，复制的行数减半（避免粘贴内容过长）；后端仍取满 MAX_LINES
    const FRONTEND_MAX_LINES: usize = MAX_LINES / 2;

    let base = config::get_base_dir(&app_handle);
    let service = config::get_service_log_path(&app_handle, Some(ctx.profile()));
    let desktop = base.join("logs").join("desktop.log");
    let frontend = base.join("logs").join("desktop.frontdesk.log");

    // 环境信息：桌面端应用版本、dsh 发行版本、Node 版本、系统平台/架构，以及当前
    // 档案名与已安装插件列表，便于报障时快速定位环境差异。
    // 插件名取 npm 包名（profile `dependencies` 的依赖键），与 `dsh plugin <cmd> <id>`
    // 及插件面板一致；版本解析不出时只留包名，避免出现读起来像被截断的 `name@`。
    let dsh_version =
        core::active_version(&app_handle).or_else(|| config::get_dsh_version(&app_handle));
    let mut plugins = plugin::watch::list(&ctx, &app_handle);
    // 稳定排序：插件面板按加载顺序展示，报障块按包名字典序，便于两次日志对比差异。
    // 必须在拼上 `@version` 之前排，否则 `foo@1` 会排到 `foo-bar@1` 之后。
    plugins.sort_by(|a, b| a.id.cmp(&b.id));
    let plugin_lines: Vec<String> = plugins
        .iter()
        .map(|p| {
            if p.version.is_empty() {
                p.id.clone()
            } else {
                format!("{}@{}", p.id, p.version)
            }
        })
        .collect();
    let app_version = app_handle.package_info().version.to_string();
    let env_text = format_env_info(
        &app_version,
        dsh_version.as_deref(),
        &config::get_active_node_version(&app_handle),
        std::env::consts::OS,
        std::env::consts::ARCH,
        ctx.profile(),
        &plugin_lines,
    );

    let service_text = read_service_log_lines(&service, MAX_LINES);
    let frontend_text = read_tail(&frontend, FRONTEND_MAX_LINES, false);
    let backend_text = read_tail(&desktop, MAX_LINES, true);

    Ok(format!(
        "### 环境信息\n\n{}\n\n### 服务日志\n\n```\n{}\n```\n\n### 前台日志\n\n```\n{}\n```\n\n### 后台日志\n\n```\n{}\n```",
        env_text,
        service_text.trim_end(),
        frontend_text.trim_end(),
        backend_text.trim_end()
    ))
}

pub(super) fn read_tail(path: &std::path::Path, max_lines: usize, filter_frontend: bool) -> String {
    use std::io::{BufRead, BufReader, Seek, SeekFrom};
    if max_lines == 0 {
        return String::new();
    }
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(_) => return String::new(),
    };
    let tail_window = (max_lines.saturating_mul(2)).max(64) as u64;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let want = len.min(tail_window.saturating_mul(64).max(64 * 1024));
    let mut start = len.saturating_sub(want);
    let mut picked: Vec<String> = Vec::new();
    loop {
        if file.seek(SeekFrom::Start(start)).is_err() {
            return String::new();
        }
        picked.clear();
        let cloned = match file.try_clone() {
            Ok(cloned) => cloned,
            Err(_) => return String::new(),
        };
        let mut reader = BufReader::new(cloned);
        if start > 0 {
            let mut sink = Vec::new();
            if reader.read_until(b'\n', &mut sink).is_err() {
                return String::new();
            }
        }
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if line.last() == Some(&b'\n') {
                        line.pop();
                        if line.last() == Some(&b'\r') {
                            line.pop();
                        }
                    }
                    let decoded = crate::utils::decode_process_line(&line);
                    if filter_frontend && is_frontend_log_line(&decoded) {
                        continue;
                    }
                    picked.push(decoded);
                }
                Err(_) => return String::new(),
            }
        }
        if picked.len() >= max_lines || start == 0 {
            break;
        }
        start = start.saturating_sub(want.div_ceil(2).max(4096));
    }
    let keep_from = picked.len().saturating_sub(max_lines);
    picked[keep_from..].join("\n")
}

pub(super) fn is_frontend_log_line(line: &str) -> bool {
    const MARKERS: [&str; 5] = [
        "TRACE frontend:",
        "DEBUG frontend:",
        "INFO frontend:",
        "WARN frontend:",
        "ERROR frontend:",
    ];
    let trimmed = line.trim_start();
    MARKERS.iter().any(|marker| trimmed.contains(marker))
}
