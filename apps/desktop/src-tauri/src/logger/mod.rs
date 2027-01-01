//! 统一日志底座 — `log` 外观代理 `tracing` 栈
//!
//! 目标：
//! - 后端：`log::*`（业务，`dsh` target 表示 Harness 输出）→ `tracing` 经 `tracing_log::LogTracer` → `tracing-subscriber` + `tracing-appender`（non-blocking）+ `EnvFilter`
//! - 格式：`[YYYY-MM-DD HH:MM:SS.mmmZ] LEVEL target: message`（例 `INFO dsh:` / `INFO frontend:`）
//! - 轮转：`desktop.log` + `desktop.frontdesk.log` 各 5MiB，保留 `.1 ~ .3`
//! - 降噪：`reqwest`/`hyper` 默认 `warn`，可通过 `RUST_LOG=reqwest=debug` 覆盖

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use tracing_appender::non_blocking::{NonBlocking, WorkerGuard};
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::fmt::time::OffsetTime;
use tracing_subscriber::layer::{Layer, SubscriberExt};
use tracing_subscriber::{fmt, util::SubscriberInitExt, EnvFilter};

use crate::config::{APP_DATA_DEV_DIR_NAME, APP_IDENTIFIER};

const LOG_FILE_NAME: &str = "desktop.log";
const FRONTDESK_LOG_FILE_NAME: &str = "desktop.frontdesk.log";
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
const MAX_BACKUPS: usize = 3;

static FILE_GUARD: OnceLock<WorkerGuard> = OnceLock::new();
static FRONTDESK_GUARD: OnceLock<WorkerGuard> = OnceLock::new();
static FRONTDESK_WRITER: OnceLock<NonBlocking> = OnceLock::new();

pub(crate) fn identifier_dir() -> Option<PathBuf> {
    match crate::config::e2e_app_data_dir() {
        Ok(Some(directory)) => return Some(directory),
        Err(_) => return None,
        Ok(None) => {}
    }
    #[cfg(target_os = "windows")]
    {
        let appdata = std::env::var("APPDATA").ok()?;
        return Some(PathBuf::from(appdata).join(APP_IDENTIFIER));
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var("HOME").ok()?;
        return Some(
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join(APP_IDENTIFIER),
        );
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let base = std::env::var("XDG_DATA_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var("HOME")
                    .ok()
                    .map(|h| PathBuf::from(h).join(".local/share"))
            })?;
        return Some(base.join(APP_IDENTIFIER));
    }
    #[allow(unreachable_code)]
    None
}

/// debug 构建在 `identifier` 目录下多一层 `dev/`，与 `config::get_base_dir` 同口径。
fn apply_dev_segment(base: PathBuf) -> PathBuf {
    if cfg!(debug_assertions) {
        base.join(APP_DATA_DEV_DIR_NAME)
    } else {
        base
    }
}

/// 本进程写日志用的应用数据目录。
///
/// dev 与 release 共用同一个 `identifier`（`dsh-tauri`），不隔离就会让两个本可同时
/// 运行的进程打开同一个 `desktop.log`：日志互相交错，5 MiB 轮转的归档 rename 还会
/// 彼此抢（一方 rename 完，另一方仍按旧长度 append）。核心安装目录、运行时与 Store
/// 都已按 `dev/` 隔离，日志必须同口径。
fn app_data_dir() -> Option<PathBuf> {
    identifier_dir().map(apply_dev_segment)
}

pub(crate) fn log_file_path() -> Option<PathBuf> {
    Some(app_data_dir()?.join("logs").join(LOG_FILE_NAME))
}

fn frontdesk_log_file_path() -> Option<PathBuf> {
    Some(app_data_dir()?.join("logs").join(FRONTDESK_LOG_FILE_NAME))
}

fn backup_path(base: &Path, n: usize) -> PathBuf {
    if n == 0 {
        base.to_path_buf()
    } else {
        PathBuf::from(format!("{}.{}", base.display(), n))
    }
}

struct SizeRotatingWriter {
    path: PathBuf,
    state: Mutex<WriterState>,
    max_bytes: u64,
    max_backups: usize,
}

#[derive(Default)]
struct WriterState {
    file: Option<File>,
    /// 当前文件已写入的字节数：打开文件时由 `metadata().len()` 初始化，轮转后归零。
    /// 之后每次写入只做内存累加，正常写日志路径不再逐条 `fstat`。
    written_bytes: u64,
}

impl SizeRotatingWriter {
    fn new(path: PathBuf, max_bytes: u64, max_backups: usize) -> Self {
        Self {
            path,
            state: Mutex::new(WriterState::default()),
            max_bytes,
            max_backups,
        }
    }
    fn ensure_file(&self) -> io::Result<()> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.file.is_some() {
            return Ok(());
        }
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        // 只有打开（或轮转后重开）文件时读一次长度：进程启动前已有的日志也要计入上限。
        state.written_bytes = f.metadata().map_or(0, |m| m.len());
        state.file = Some(f);
        Ok(())
    }
    /// 关闭当前文件并把 `.1 ~ .max_backups` 依次后移。调用方必须已持有 `state` 锁，
    /// 让「写满判定 → 关闭 → 改名」对并发写入保持原子。
    fn rotate_locked(&self, state: &mut WriterState) {
        state.file = None;
        state.written_bytes = 0;
        let _ = std::fs::remove_file(backup_path(&self.path, self.max_backups));
        for i in (1..=self.max_backups).rev() {
            let src = backup_path(&self.path, i - 1);
            let dst = backup_path(&self.path, i);
            if src.exists() {
                let _ = std::fs::rename(&src, &dst);
            }
        }
    }

    /// 供单测直接校验 `&self` 追加写入与轮转逻辑
    #[cfg(test)]
    fn append_bytes(&self, buf: &[u8]) -> io::Result<()> {
        let _ = self.ensure_file();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(f) = state.file.as_mut() else {
            return Ok(());
        };
        f.write_all(buf)?;
        let _ = f.flush();
        state.written_bytes = state.written_bytes.saturating_add(buf.len() as u64);
        if state.written_bytes > self.max_bytes {
            self.rotate_locked(&mut state);
        }
        Ok(())
    }

    fn write_and_rotate(&self, buf: &[u8]) -> io::Result<usize> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(f) = state.file.as_mut() else {
            return Ok(buf.len());
        };
        let n = f.write(buf)?;
        let _ = f.flush();
        state.written_bytes = state.written_bytes.saturating_add(n as u64);
        if state.written_bytes > self.max_bytes {
            self.rotate_locked(&mut state);
        }
        Ok(n)
    }
    fn flush_file(&self) -> io::Result<()> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = state.file.as_mut() {
            f.flush()
        } else {
            Ok(())
        }
    }
}

impl Write for SizeRotatingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _ = self.ensure_file();
        self.write_and_rotate(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_file()
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for SizeRotatingWriter {
    type Writer = SizeRotatingWriterGuard<'a>;
    fn make_writer(&'a self) -> Self::Writer {
        let _ = self.ensure_file();
        SizeRotatingWriterGuard { parent: self }
    }
}

struct SizeRotatingWriterGuard<'a> {
    parent: &'a SizeRotatingWriter,
}

impl<'a> Write for SizeRotatingWriterGuard<'a> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.parent.write_and_rotate(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.parent.flush_file()
    }
}

fn build_env_filter() -> EnvFilter {
    let raw = std::env::var("RUST_LOG").unwrap_or_else(|_| "info".to_string());
    let mut filter_str = raw.clone();
    if !filter_str.contains("reqwest") {
        filter_str.push_str(",reqwest=warn");
    }
    if !filter_str.contains("hyper") {
        filter_str.push_str(",hyper=warn");
    }
    EnvFilter::try_new(filter_str).unwrap_or_else(|_| EnvFilter::new("info"))
}

pub fn init() {
    let _ = tracing_log::LogTracer::init();
    let filter = build_env_filter();
    let file_writer: Option<(NonBlocking, WorkerGuard)> = log_file_path().map(|path| {
        let rotating = SizeRotatingWriter::new(path, MAX_LOG_BYTES, MAX_BACKUPS);
        tracing_appender::non_blocking(rotating)
    });
    // 前端独立文件：desktop.frontdesk.log（与 dsh 的 `target: "dsh"` 标识对称，`target: "frontend"`）
    // 复用 non_blocking 后台写入线程，避免同步 Tauri IPC 在主 UI 线程执行磁盘写、flush 与文件轮转。
    if let Some(path) = frontdesk_log_file_path() {
        let rotating = SizeRotatingWriter::new(path, MAX_LOG_BYTES, MAX_BACKUPS);
        let (nb, guard) = tracing_appender::non_blocking(rotating);
        let _ = FRONTDESK_GUARD.set(guard);
        let _ = FRONTDESK_WRITER.set(nb);
    }
    let timer = OffsetTime::new(
        time::UtcOffset::UTC,
        time::format_description::parse_borrowed::<2>(
            "[year]-[month]-[day] [hour]:[minute]:[second].[subsecond digits:3]Z",
        )
        .unwrap(),
    );
    let stdout_layer = fmt::layer()
        .with_writer(std::io::stdout)
        .with_timer(timer.clone())
        .with_target(true)
        .with_ansi(true)
        .with_level(true);
    if let Some((nb, guard)) = file_writer {
        let _ = FILE_GUARD.set(guard);
        // 文件层对前端 `target: "frontend"` 直接跳过：前端 `console.*` 只进
        // `desktop.frontdesk.log`（log_frontend 直写），不混入后端 `desktop.log`，
        // 避免前端日志及其多行堆栈把后端日志挤没（复制运行日志时更清晰）。
        let file_layer = fmt::layer()
            .with_writer(nb)
            .with_timer(timer)
            .with_target(true)
            .with_ansi(false)
            .with_level(true)
            .with_filter(filter_fn(|meta| meta.target() != "frontend"));
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(stdout_layer)
            .with(file_layer)
            .try_init();
    } else {
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(stdout_layer)
            .try_init();
    }
}

#[derive(Debug, Clone, Copy)]
pub enum FrontendLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl FrontendLevel {
    pub fn from_str(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "trace" => Self::Trace,
            "debug" => Self::Debug,
            "info" => Self::Info,
            "warn" => Self::Warn,
            "error" => Self::Error,
            _ => Self::Info,
        }
    }
}

fn frontend_time_format() -> &'static [time::format_description::FormatItem<'static>] {
    static FORMAT: OnceLock<Vec<time::format_description::FormatItem<'static>>> = OnceLock::new();
    FORMAT.get_or_init(|| {
        time::format_description::parse_borrowed::<2>(
            "[year]-[month]-[day] [hour]:[minute]:[second].[subsecond digits:3]Z",
        )
        .unwrap_or_default()
    })
}

pub fn log_frontend(level: FrontendLevel, target: &str, message: &str) {
    emit_frontend_stdout(level, target, message);
    let line = frontend_line(level, target, message);
    if let Some(w) = FRONTDESK_WRITER.get() {
        let mut writer = w.clone();
        let _ = writer.write_all(line.as_bytes());
    }
}

/// 前端一次 flush 的批量落盘：整批拼接后一次推入后台非阻塞写入通道。
///
/// 前端 `console.*` 已按 120ms 窗口合并，逐条走 `log_frontend` 会产生 N 次
/// 通道投递与后台写入，批量入口把它们压成一次。
pub fn log_frontend_batch(entries: &[(FrontendLevel, String, String)]) {
    if entries.is_empty() {
        return;
    }
    let mut buf = String::with_capacity(entries.len().saturating_mul(96));
    for (level, target, message) in entries {
        emit_frontend_stdout(*level, target, message);
        buf.push_str(&frontend_line(*level, target, message));
    }
    if let Some(w) = FRONTDESK_WRITER.get() {
        let mut writer = w.clone();
        let _ = writer.write_all(buf.as_bytes());
    }
}

fn emit_frontend_stdout(level: FrontendLevel, target: &str, message: &str) {
    let is_generic_frontend = target == "frontend";
    let prefixed = if is_generic_frontend {
        message.to_string()
    } else {
        format!("[{}] {}", target, message)
    };
    // 1) 终端 stdout（tracing 层，带 ANSI、受 RUST_LOG 过滤）
    match level {
        FrontendLevel::Trace => log::trace!(target: "frontend", "{}", prefixed),
        FrontendLevel::Debug => log::debug!(target: "frontend", "{}", prefixed),
        FrontendLevel::Info => log::info!(target: "frontend", "{}", prefixed),
        FrontendLevel::Warn => log::warn!(target: "frontend", "{}", prefixed),
        FrontendLevel::Error => log::error!(target: "frontend", "{}", prefixed),
    }
}

/// 单条前端日志的文件行（自格式化，避免再经 EnvFilter 过滤丢失）。
fn frontend_line(level: FrontendLevel, target: &str, message: &str) -> String {
    let level_str = match level {
        FrontendLevel::Trace => "TRACE",
        FrontendLevel::Debug => "DEBUG",
        FrontendLevel::Info => "INFO",
        FrontendLevel::Warn => "WARN",
        FrontendLevel::Error => "ERROR",
    };
    let ts = time::OffsetDateTime::now_utc()
        .format(frontend_time_format())
        .unwrap_or_else(|_| "1970-01-01 00:00:00.000Z".to_string());
    if target == "frontend" {
        format!("[{}] {:>5} frontend: {}\n", ts, level_str, message)
    } else {
        format!(
            "[{}] {:>5} frontend: [{}] {}\n",
            ts, level_str, target, message
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::fmt::MakeWriter;

    struct TempLogDir(PathBuf);

    impl TempLogDir {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "dsh-logger-{}-{nonce}-{sequence}",
                std::process::id()
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempLogDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn rotating_writer_keeps_exact_limit_and_reopens_after_overflow() {
        for append in [false, true] {
            let dir = TempLogDir::new();
            let path = dir.0.join("desktop.log");
            std::fs::write(&path, b"ab").unwrap();
            let mut writer = SizeRotatingWriter::new(path.clone(), 4, 3);
            if append {
                writer.append_bytes(b"cd").unwrap();
            } else {
                writer.write_all(b"cd").unwrap();
            }
            assert_eq!(std::fs::read(&path).unwrap(), b"abcd");
            assert!(!backup_path(&path, 1).exists());
            if append {
                writer.append_bytes(b"e").unwrap();
            } else {
                assert_eq!(writer.write(b"e").unwrap(), 1);
            }
            assert!(!path.exists());
            assert_eq!(std::fs::read(backup_path(&path, 1)).unwrap(), b"abcde");
            if append {
                writer.append_bytes(b"new").unwrap();
            } else {
                writer.write_all(b"new").unwrap();
                writer.flush().unwrap();
            }
            assert_eq!(std::fs::read(&path).unwrap(), b"new");
            assert_eq!(std::fs::read(backup_path(&path, 1)).unwrap(), b"abcde");
        }
    }

    #[test]
    fn rotating_writer_retains_only_three_newest_backups() {
        let dir = TempLogDir::new();
        let path = dir.0.join("desktop.log");
        let writer = SizeRotatingWriter::new(path.clone(), 1, 3);
        for bytes in [b"aa", b"bb", b"cc", b"dd"] {
            writer.append_bytes(bytes).unwrap();
        }
        assert!(!path.exists());
        assert_eq!(std::fs::read(backup_path(&path, 1)).unwrap(), b"dd");
        assert_eq!(std::fs::read(backup_path(&path, 2)).unwrap(), b"cc");
        assert_eq!(std::fs::read(backup_path(&path, 3)).unwrap(), b"bb");
        assert!(!backup_path(&path, 4).exists());
    }

    #[test]
    fn rotating_writer_guard_reopens_only_when_new_guard_is_created() {
        let dir = TempLogDir::new();
        let path = dir.0.join("desktop.log");
        let writer = SizeRotatingWriter::new(path.clone(), 1, 3);
        let mut guard = writer.make_writer();
        assert_eq!(guard.write(b"ab").unwrap(), 2);
        assert_eq!(guard.write(b"ignored").unwrap(), 7);
        guard.flush().unwrap();
        assert!(!path.exists());
        assert_eq!(std::fs::read(backup_path(&path, 1)).unwrap(), b"ab");
        let mut next_guard = writer.make_writer();
        assert_eq!(next_guard.write(b"c").unwrap(), 1);
        next_guard.flush().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"c");
    }

    #[test]
    fn rotating_writer_silently_drops_failed_opens_and_retries_next_write() {
        let dir = TempLogDir::new();
        let blocker = dir.0.join("blocked");
        std::fs::write(&blocker, b"file").unwrap();
        let path = blocker.join("desktop.log");
        let mut writer = SizeRotatingWriter::new(path.clone(), 4, 3);
        assert!(writer.ensure_file().is_err());
        writer.append_bytes(b"lost").unwrap();
        assert_eq!(writer.write(b"lost").unwrap(), 4);
        writer.flush().unwrap();
        {
            let mut guard = writer.make_writer();
            assert_eq!(guard.write(b"lost").unwrap(), 4);
            guard.flush().unwrap();
        }
        std::fs::remove_file(&blocker).unwrap();
        writer.write_all(b"ok").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"ok");
    }

    #[test]
    #[allow(clippy::assertions_on_constants)]
    fn debug_logs_are_separated_from_release() {
        // dev 与 release 共用 identifier；不隔离会让两个进程写同一个 desktop.log。
        assert!(cfg!(debug_assertions), "cargo test 构建为 debug");
        let base = PathBuf::from("/tmp/dsh-tauri");
        assert_eq!(
            apply_dev_segment(base.clone()),
            base.join(APP_DATA_DEV_DIR_NAME)
        );
    }
    #[test]
    fn backup_path_naming() {
        let base = PathBuf::from("/tmp/desktop.log");
        assert_eq!(backup_path(&base, 0), PathBuf::from("/tmp/desktop.log"));
        assert_eq!(backup_path(&base, 1), PathBuf::from("/tmp/desktop.log.1"));
        assert_eq!(backup_path(&base, 3), PathBuf::from("/tmp/desktop.log.3"));
    }
    #[test]
    fn env_filter_defaults_no_panic() {
        let _ = build_env_filter();
    }
    #[test]
    fn frontend_line_formats_level_target_and_newline() {
        let generic = frontend_line(FrontendLevel::Warn, "frontend", "hello");
        assert!(generic.ends_with(" WARN frontend: hello\n"), "{generic}");
        assert!(!generic.contains("[frontend]"), "{generic}");
        assert!(generic.starts_with('[') && generic.contains("Z]"), "{generic}");

        let tagged = frontend_line(FrontendLevel::Error, "Boot", "boom");
        assert!(tagged.ends_with(" ERROR frontend: [Boot] boom\n"), "{tagged}");
    }

    #[test]
    fn frontend_level_parse() {
        assert!(matches!(
            FrontendLevel::from_str("warn"),
            FrontendLevel::Warn
        ));
        assert!(matches!(
            FrontendLevel::from_str("WARN"),
            FrontendLevel::Warn
        ));
        assert!(matches!(
            FrontendLevel::from_str("unknown"),
            FrontendLevel::Info
        ));
    }

    #[cfg(windows)]
    fn expected_default_identifier(root: &Path) -> PathBuf {
        root.join("default-appdata").join(APP_IDENTIFIER)
    }

    #[cfg(target_os = "macos")]
    fn expected_default_identifier(root: &Path) -> PathBuf {
        root.join("home").join("Library").join("Application Support").join(APP_IDENTIFIER)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn expected_default_identifier(root: &Path) -> PathBuf {
        root.join("xdg").join(APP_IDENTIFIER)
    }

    #[test]
    fn log_file_path_follows_actual_identifier_dev_e2e_and_ignores_download_cache_override() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path();
        for mode in ["default", "e2e-valid", "e2e-invalid"] {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", "logger::tests::log_file_path_child", "--nocapture"])
                .env("DSH_TEST_LOG_PATH_MODE", mode)
                .env("DSH_TEST_LOG_ROOT", root)
                .env("DSH_DOWNLOAD_CACHE_DIR", root.join("cache-override"))
                .env_remove("TAURI_WEBDRIVER_PORT")
                .env_remove("DSH_E2E_HOME");
            #[cfg(windows)]
            command.env("APPDATA", root.join("default-appdata"));
            #[cfg(target_os = "macos")]
            command.env("HOME", root.join("home"));
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                command.env("XDG_DATA_HOME", root.join("xdg"));
                command.env("HOME", root.join("home"));
            }
            if mode != "default" {
                command.env("TAURI_WEBDRIVER_PORT", "4445");
                if mode == "e2e-valid" {
                    command.env("DSH_E2E_HOME", root.join("e2e"));
                } else {
                    command.env("DSH_E2E_HOME", "relative");
                }
            }
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                command.creation_flags(0x0800_0000);
            }
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "{mode}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("LOG_PATH_VERIFIED"));
        }
    }

    #[test]
    fn log_file_path_child() {
        let Ok(mode) = std::env::var("DSH_TEST_LOG_PATH_MODE") else {
            return;
        };
        let root = PathBuf::from(std::env::var_os("DSH_TEST_LOG_ROOT").unwrap());
        if mode == "e2e-invalid" {
            assert_eq!(identifier_dir(), None);
            assert_eq!(log_file_path(), None);
        } else {
            let identifier = if mode == "e2e-valid" {
                root.join("e2e").join("app-data")
            } else {
                expected_default_identifier(&root)
            };
            let log_dir = if cfg!(debug_assertions) {
                identifier.join(APP_DATA_DEV_DIR_NAME)
            } else {
                identifier.clone()
            };
            assert_eq!(identifier_dir(), Some(identifier));
            assert_eq!(log_file_path(), Some(log_dir.join("logs").join(LOG_FILE_NAME)));
            assert!(!log_file_path().unwrap().starts_with(root.join("cache-override")));
        }
        println!("LOG_PATH_VERIFIED");
    }
}
