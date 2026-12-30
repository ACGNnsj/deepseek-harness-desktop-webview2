use super::*;

#[cfg(test)]
pub(in crate::service::workflow) fn with_output_reader_failure<T>(reader: usize, task: impl FnOnce() -> T) -> T {
    struct Reset(usize);
    impl Drop for Reset {
        fn drop(&mut self) {
            OUTPUT_READER_FAILURE.set(self.0);
        }
    }
    let _reset = Reset(OUTPUT_READER_FAILURE.replace(reader));
    task()
}

#[cfg(test)]
pub(super) fn check_output_reader_spawn() -> io::Result<()> {
    if OUTPUT_READER_FAILURE.with(|failure| {
        let remaining = failure.get();
        failure.set(remaining.saturating_sub(1));
        remaining == 1
    }) {
        return Err(io::Error::other("injected output reader spawn failure"));
    }
    Ok(())
}

pub fn spawn_output_readers<R1, R2>(
    ctx: &super::super::instances::ProfileCtx,
    services: &WorkflowServices,
    stdout: Option<R1>,
    stderr: Option<R2>,
    log_path: PathBuf,
) -> io::Result<mpsc::Receiver<bool>>
where
    R1: Read + Send + 'static,
    R2: Read + Send + 'static,
{
    if let Some(stdout) = stdout {
        let log_path = log_path.clone();
        let instance = ctx.instance();
        let generation = instance
            .launch_url
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let port = *instance
            .port
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let progress = instance
            .output_progress
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        #[cfg(test)]
        check_output_reader_spawn()?;
        let log_services = services.clone();
        thread::Builder::new().spawn(move || {
            drain_subprocess_output(&log_services, BufReader::new(stdout), log_path,
                log::Level::Info, |line| {
                progress.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if let Some((port, url)) = port
                    .and_then(|port| super::super::auth::launch_url_in(line, port).map(|url| (port, url)))
                {
                    let mut output = generation.lock().unwrap_or_else(|error| error.into_inner());
                    if output.is_none() {
                        *output = Some((port, url));
                    }
                }
            });
        })?;
    }

    let (signature, receiver) = mpsc::channel();
    if let Some(stderr) = stderr {
        #[cfg(test)]
        check_output_reader_spawn()?;
        let log_services = services.clone();
        thread::Builder::new().spawn(move || {
            let mut reported = false;
            drain_subprocess_output(&log_services, BufReader::new(stderr), log_path,
                log::Level::Warn, |line| {
                if !reported && line.contains("duplicate loader entry") {
                    reported = true;
                    let _ = signature.send(true);
                }
            });
            let _ = signature.send(false);
        })?;
    }
    Ok(receiver)
}

#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TailSource {
    Stdout,
    Stderr,
}

#[cfg_attr(not(unix), allow(dead_code))]
pub(super) struct HarnessOutputTail {
    pub(super) log_path: PathBuf,
    pub(super) start_offset: u64,
    pub(super) pid: u32,
    pub(super) port: u16,
    pub(super) pid_path: PathBuf,
    pub(super) generation: super::super::instances::LaunchUrl,
    pub(super) progress: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub(super) source: TailSource,
    pub(super) signature: Option<mpsc::Sender<bool>>,
}

#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn detached_stderr_log_path(log_path: &Path) -> PathBuf {
    let mut name = log_path.file_name().unwrap_or_default().to_os_string();
    name.push(".stderr");
    log_path.with_file_name(name)
}

pub(crate) fn detached_control_log_path(log_path: &Path) -> PathBuf {
    let mut path = log_path.as_os_str().to_os_string();
    path.push(".control");
    PathBuf::from(path)
}

#[cfg_attr(not(unix), allow(dead_code))]
pub(in crate::service::workflow) fn spawn_detached_output_reader(
    ctx: &super::super::instances::ProfileCtx,
    services: &WorkflowServices,
    log_path: PathBuf,
    start_offset: u64,
    stderr_log_path: PathBuf,
    stderr_start_offset: u64,
    pid: u32,
    port: u16,
    pid_path: PathBuf,
    start_time: Option<String>,
) -> io::Result<mpsc::Receiver<bool>> {
    let instance = ctx.instance();
    let generation = instance
        .launch_url
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let progress = instance
        .output_progress
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let (signature, receiver) = mpsc::channel();
    let generation_for_stdout = generation.clone();
    let progress_for_stdout = progress.clone();
    let pid_path_for_stdout = pid_path.clone();
    let liveness_pid = pid;
    let stdout_start_time = start_time.clone();
    let tail_services_stdout = services.clone();
    thread::Builder::new()
        .name("harness-output-tail".into())
        .spawn(move || {
            tail_harness_output(
                HarnessOutputTail {
                    log_path,
                    start_offset,
                    pid,
                    port,
                    pid_path: pid_path_for_stdout,
                    generation: generation_for_stdout,
                    progress: progress_for_stdout,
                    source: TailSource::Stdout,
                    signature: None,
                },
                || {
                    super::super::daemon::owned_process_alive(liveness_pid, stdout_start_time.as_deref())
                },
                tail_services_stdout,
            );
        })?;
    let tail_services_stderr = services.clone();
    thread::Builder::new()
        .name("harness-stderr-tail".into())
        .spawn(move || {
            tail_harness_output(
                HarnessOutputTail {
                    log_path: stderr_log_path,
                    start_offset: stderr_start_offset,
                    pid,
                    port,
                    pid_path,
                    generation,
                    progress,
                    source: TailSource::Stderr,
                    signature: Some(signature),
                },
                || super::super::daemon::owned_process_alive(liveness_pid, start_time.as_deref()),
                tail_services_stderr,
            );
        })?;
    Ok(receiver)
}

pub(super) struct TailLineHandler {
    progress: std::sync::Arc<std::sync::atomic::AtomicU64>,
    source: TailSource,
    generation: super::super::instances::LaunchUrl,
    pid_path: PathBuf,
    pid: u32,
    port: u16,
    signature: Option<mpsc::Sender<bool>>,
    reported_duplicate: bool,
    url_captured: bool,
    pending_launch_url: Option<String>,
    next_url_retry: Instant,
}

impl TailLineHandler {
    fn send_signature(&self, value: bool) {
        if let Some(signature) = &self.signature {
            let _ = signature.send(value);
        }
    }

    fn control_captured(&self) -> bool {
        match self.source {
            TailSource::Stdout => self.url_captured,
            TailSource::Stderr => self.reported_duplicate,
        }
    }

    fn retry_pending_launch_url(&mut self, force: bool) {
        let now = Instant::now();
        if !force && now < self.next_url_retry {
            return;
        }
        let outcome = {
            let Some(url) = self.pending_launch_url.as_deref() else {
                return;
            };
            super::super::daemon::record_launch_url(&self.pid_path, self.pid, self.port, url)
        };
        match outcome {
            super::super::daemon::LaunchUrlRecord::Recorded
            | super::super::daemon::LaunchUrlRecord::MarkerGone => {
                self.pending_launch_url = None;
            }
            super::super::daemon::LaunchUrlRecord::Retryable => {
                self.next_url_retry = Instant::now() + Duration::from_millis(500);
            }
        }
    }

    fn handle(&mut self, line: &str) {
        self.progress
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if self.source == TailSource::Stderr
            && !self.reported_duplicate
            && line.contains("duplicate loader entry")
        {
            self.reported_duplicate = true;
            self.send_signature(true);
        }
        if self.source == TailSource::Stdout
            && !self.url_captured
            && let Some(url) = super::super::auth::launch_url_in(line, self.port)
        {
            let mut captured = false;
            {
                let mut output = self
                    .generation
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if output.is_none() {
                    *output = Some((self.port, url.clone()));
                    captured = true;
                }
            }
            self.url_captured = true;
            if captured {
                self.pending_launch_url = Some(url);
            }
        }
        if self.source == TailSource::Stdout {
            self.retry_pending_launch_url(false);
        }
        log::info!(target: "dsh", "{line}");
    }
}

pub(super) fn drain_tail_handler(
    file: &mut std::fs::File,
    offset: &mut u64,
    pending: &mut Vec<u8>,
    handler: &mut TailLineHandler,
) -> bool {
    let mut process_line = |line: &str| handler.handle(line);
    drain_tail_file(file, offset, pending, &mut process_line)
}

pub(super) fn flush_tail_handler(pending: &mut Vec<u8>, handler: &mut TailLineHandler) {
    let mut process_line = |line: &str| handler.handle(line);
    flush_tail_pending(pending, &mut process_line);
}

pub(super) fn switch_tail_to_active_log(
    #[cfg_attr(windows, allow(unused_variables))] log_path: &Path,
    file: &mut std::fs::File,
    offset: &mut u64,
    pending: &mut Vec<u8>,
    handler: &mut TailLineHandler,
    open_at: &impl Fn(u64) -> io::Result<std::fs::File>,
) -> Option<std::fs::File> {
    drain_tail_handler(file, offset, pending, handler);
    let fresh = open_at(0).ok()?;
    flush_tail_handler(pending, handler);
    #[cfg(unix)]
    recover_intermediate_backups(log_path, file, &fresh, handler);
    Some(fresh)
}

pub(super) enum TailPoll {
    Progressed,
    RetryFile,
    Idle,
}

/// relay 先写控制旁路；即使首次打开前活动日志已轮转，启动 URL / 重复加载标记仍可恢复。
pub(super) fn recover_relay_control_line(log_path: &Path, handler: &mut TailLineHandler) {
    let Ok(contents) = std::fs::read(detached_control_log_path(log_path)) else {
        return;
    };
    let mut pending = contents;
    drain_pending_lines(&mut pending, &mut |line| handler.handle(line));
}

pub(super) fn open_tail_file(
    log_path: &Path,
    start_offset: u64,
    open_at: &impl Fn(u64) -> io::Result<std::fs::File>,
    handler: &mut TailLineHandler,
    alive: &impl Fn() -> bool,
) -> Option<(std::fs::File, u64)> {
    if let Ok(file) = open_at(start_offset) {
        return Some((file, start_offset));
    }
    #[cfg(unix)]
    if start_offset > 0 {
        drain_backup_from_offset(log_path, 1, start_offset, handler);
    }
    let mut next_liveness = Instant::now() + Duration::from_millis(500);
    loop {
        // 活动日志重建期间也要消费控制旁路：relay 已写入启动 URL 时先恢复，
        // 不能等文件能打开才读旁路，否则 Harness 迟迟得不到 URL 会一直未就绪。
        if !handler.control_captured() {
            recover_relay_control_line(log_path, handler);
        }
        if let Ok(fresh) = open_at(0) {
            return Some((fresh, 0));
        }
        if Instant::now() >= next_liveness {
            next_liveness = Instant::now() + Duration::from_millis(500);
            if !alive() {
                handler.send_signature(false);
                return None;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn poll_active_log_tail(
    services: &WorkflowServices,
    log_path: &Path,
    file: &mut std::fs::File,
    offset: &mut u64,
    pending: &mut Vec<u8>,
    handler: &mut TailLineHandler,
    clear_epoch: &mut u64,
    open_at: &impl Fn(u64) -> io::Result<std::fs::File>,
) -> TailPoll {
    let _clear_guard = lock_service_log_tail(services);
    let observed_clear_epoch = service_log_clear_epoch(services, log_path);
    if observed_clear_epoch != *clear_epoch {
        let Ok(fresh) = open_at(0) else {
            return TailPoll::RetryFile;
        };
        *clear_epoch = observed_clear_epoch;
        *offset = 0;
        pending.clear();
        *file = fresh;
    }
    if !same_log_file(file, log_path) {
        let Some(fresh) = switch_tail_to_active_log(
            log_path,
            file,
            offset,
            pending,
            handler,
            open_at,
        ) else {
            return TailPoll::RetryFile;
        };
        *file = fresh;
        *offset = 0;
    }
    if drain_tail_handler(file, offset, pending, handler) {
        return TailPoll::Progressed;
    }
    if same_log_file(file, log_path)
        && let Ok(meta) = file.metadata()
        && meta.len() < *offset
    {
        let Ok(fresh) = open_at(0) else {
            return TailPoll::RetryFile;
        };
        *offset = 0;
        pending.clear();
        *file = fresh;
        return TailPoll::Progressed;
    }
    TailPoll::Idle
}

pub(super) fn wait_for_tail_retry(alive: &impl Fn() -> bool, next_liveness: &mut Instant) -> bool {
    if Instant::now() >= *next_liveness {
        *next_liveness = Instant::now() + Duration::from_millis(500);
        if !alive() {
            return false;
        }
    }
    thread::sleep(Duration::from_millis(20));
    true
}

pub(super) fn drain_closed_tail(
    services: &WorkflowServices,
    log_path: &Path,
    file: &mut std::fs::File,
    offset: &mut u64,
    pending: &mut Vec<u8>,
    handler: &mut TailLineHandler,
    open_at: &impl Fn(u64) -> io::Result<std::fs::File>,
) {
    let _clear_guard = lock_service_log_tail(services);
    drain_tail_handler(file, offset, pending, handler);
    while !same_log_file(file, log_path) {
        let Some(fresh) =
            switch_tail_to_active_log(log_path, file, offset, pending, handler, open_at)
        else {
            break;
        };
        *file = fresh;
        *offset = 0;
        drain_tail_handler(file, offset, pending, handler);
    }
}

#[cfg_attr(not(unix), allow(dead_code))]
pub(super) fn tail_harness_output(tail: HarnessOutputTail, alive: impl Fn() -> bool,
    services: WorkflowServices) {
    let HarnessOutputTail {
        log_path,
        start_offset,
        pid,
        port,
        pid_path,
        generation,
        progress,
        source,
        signature,
    } = tail;
    let open_at = |offset: u64| -> io::Result<std::fs::File> {
        let mut file = std::fs::File::open(&log_path)?;
        file.seek(SeekFrom::Start(offset))?;
        Ok(file)
    };
    let mut handler = TailLineHandler {
        progress,
        source,
        generation,
        pid_path,
        pid,
        port,
        signature,
        reported_duplicate: false,
        url_captured: false,
        pending_launch_url: None,
        next_url_retry: Instant::now(),
    };
    let Some((mut file, mut offset)) =
        open_tail_file(&log_path, start_offset, &open_at, &mut handler, &alive)
    else {
        if !handler.control_captured() {
            recover_relay_control_line(&log_path, &mut handler);
        }
        handler.retry_pending_launch_url(true);
        return;
    };
    let mut pending = Vec::new();
    let mut clear_epoch = service_log_clear_epoch(&services, &log_path);
    let mut next_liveness = Instant::now() + Duration::from_millis(500);
    let mut idle_sleep = TAIL_POLL_MIN;
    loop {
        if !handler.control_captured() {
            recover_relay_control_line(&log_path, &mut handler);
        }
        handler.retry_pending_launch_url(false);
        match poll_active_log_tail(
            &services,
            &log_path,
            &mut file,
            &mut offset,
            &mut pending,
            &mut handler,
            &mut clear_epoch,
            &open_at,
        ) {
            TailPoll::Progressed => {
                idle_sleep = TAIL_POLL_MIN;
                continue;
            }
            TailPoll::RetryFile => {
                idle_sleep = TAIL_POLL_MIN;
                if !wait_for_tail_retry(&alive, &mut next_liveness) {
                    break;
                }
                continue;
            }
            TailPoll::Idle => {}
        }
        if Instant::now() >= next_liveness {
            next_liveness = Instant::now() + Duration::from_millis(500);
            if !alive() {
                drain_closed_tail(
                    &services,
                    &log_path,
                    &mut file,
                    &mut offset,
                    &mut pending,
                    &mut handler,
                    &open_at,
                );
                break;
            }
        }
        // 启动阶段尚未捕获控制行/URL 前保持最低轮询间隔，不增加首包响应延迟；
        // 进入常驻空闲后按指数退避（20ms -> 40ms -> 80ms -> 160ms -> 200ms），
        // 显著降低后台线程唤醒次数与系统调用频率。
        if !handler.control_captured() {
            idle_sleep = TAIL_POLL_MIN;
        }
        thread::sleep(idle_sleep);
        idle_sleep = next_idle_sleep(idle_sleep);
    }
    flush_tail_handler(&mut pending, &mut handler);
    handler.retry_pending_launch_url(true);
    handler.send_signature(false);
}

#[cfg_attr(not(unix), allow(dead_code))]
pub(super) fn flush_tail_pending(pending: &mut Vec<u8>, process_line: &mut impl FnMut(&str)) {
    if !pending.is_empty() {
        let line = crate::utils::decode_process_line(pending);
        pending.clear();
        process_line(&line);
    }
}

#[cfg_attr(not(unix), allow(dead_code))]
pub(super) fn drain_tail_file(
    file: &mut std::fs::File,
    offset: &mut u64,
    pending: &mut Vec<u8>,
    process_line: &mut impl FnMut(&str),
) -> bool {
    let mut progressed = false;
    let mut chunk = [0u8; 8192];
    loop {
        match file.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                progressed = true;
                *offset += read as u64;
                pending.extend_from_slice(&chunk[..read]);
                drain_pending_lines(pending, process_line);
            }
        }
    }
    progressed
}

#[cfg_attr(not(unix), allow(dead_code))]
pub(super) fn drain_pending_lines(pending: &mut Vec<u8>, process: &mut impl FnMut(&str)) {
    while let Some(position) = pending.iter().position(|byte| *byte == b'\n') {
        let mut line: Vec<u8> = pending.drain(..=position).collect();
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        let text = crate::utils::decode_process_line(&line);
        process(&text);
    }
}

#[cfg(unix)]
pub(super) fn log_file_identity(file: &std::fs::File) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    file.metadata()
        .ok()
        .map(|metadata| (metadata.dev(), metadata.ino()))
}

#[cfg(unix)]
pub(super) fn path_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path)
        .ok()
        .map(|metadata| (metadata.dev(), metadata.ino()))
}

#[cfg(unix)]
pub(super) fn same_log_file(file: &std::fs::File, path: &Path) -> bool {
    match (log_file_identity(file), path_identity(path)) {
        (Some(open), Some(current)) => open == current,
        _ => false,
    }
}

/// 尾随线程落后多轮轮转时，旧 fd 可能已位于 `.2`/`.3`；按从旧到新的顺序补读
/// 它之后的中间备份，再打开当前活动日志，避免只跳到活动文件而跳过中间启动 URL。
#[cfg(unix)]
pub(super) fn recover_intermediate_backups(
    log_path: &Path,
    open_file: &std::fs::File,
    active_file: &std::fs::File,
    handler: &mut TailLineHandler,
) {
    let Some(open_identity) = log_file_identity(open_file) else {
        return;
    };
    let mut seen = std::collections::HashSet::new();
    seen.insert(open_identity);
    if let Some(active_identity) = log_file_identity(active_file) {
        seen.insert(active_identity);
    }
    let open_backup = (1..=DSH_MAX_BACKUPS)
        .find(|index| path_identity(&indexed_log_path(log_path, *index)) == Some(open_identity));
    let newest_index = match open_backup {
        Some(index) => index.saturating_sub(1),
        None => DSH_MAX_BACKUPS,
    };
    for index in (1..=newest_index).rev() {
        let path = indexed_log_path(log_path, index);
        let Ok(mut backup) = std::fs::File::open(&path) else {
            continue;
        };
        let Some(identity) = log_file_identity(&backup) else {
            continue;
        };
        if !seen.insert(identity) {
            continue;
        }
        let mut backup_offset = 0;
        let mut backup_pending = Vec::new();
        drain_tail_handler(&mut backup, &mut backup_offset, &mut backup_pending, handler);
        flush_tail_handler(&mut backup_pending, handler);
    }
}

#[cfg(unix)]
pub(super) fn drain_backup_from_offset(
    log_path: &Path,
    backup_index: usize,
    start_offset: u64,
    handler: &mut TailLineHandler,
) {
    let Ok(mut backup) = std::fs::File::open(indexed_log_path(log_path, backup_index)) else {
        return;
    };
    if backup.seek(SeekFrom::Start(start_offset)).is_err() {
        return;
    }
    let mut backup_offset = start_offset;
    let mut backup_pending = Vec::new();
    drain_tail_handler(
        &mut backup,
        &mut backup_offset,
        &mut backup_pending,
        handler,
    );
    flush_tail_handler(&mut backup_pending, handler);
}

#[cfg(not(unix))]
pub(super) fn same_log_file(_file: &std::fs::File, _path: &Path) -> bool {
    true
}

const TAIL_POLL_MIN: Duration = Duration::from_millis(20);
const TAIL_POLL_MAX: Duration = Duration::from_millis(200);

fn next_idle_sleep(current: Duration) -> Duration {
    current.saturating_mul(2).min(TAIL_POLL_MAX)
}

#[cfg(test)]
mod tail_backoff_tests {
    use super::*;

    #[test]
    fn idle_sleep_backs_off_exponentially_and_caps_at_max() {
        let mut sleep = TAIL_POLL_MIN;
        assert_eq!(sleep, Duration::from_millis(20));
        sleep = next_idle_sleep(sleep);
        assert_eq!(sleep, Duration::from_millis(40));
        sleep = next_idle_sleep(sleep);
        assert_eq!(sleep, Duration::from_millis(80));
        sleep = next_idle_sleep(sleep);
        assert_eq!(sleep, Duration::from_millis(160));
        sleep = next_idle_sleep(sleep);
        assert_eq!(sleep, Duration::from_millis(200));
        sleep = next_idle_sleep(sleep);
        assert_eq!(sleep, Duration::from_millis(200));
    }
}
