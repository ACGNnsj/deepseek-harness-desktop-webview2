use super::plugin_process_has_exited;
use std::time::{Duration, Instant};
use std::path::Path;

/// dsh 侧 `dsh-atomic-write` 的跨进程写锁路径（`<profile>/package.json.lock`）。
pub(crate) fn plugin_writer_lock_path(profile_dir: &Path) -> std::path::PathBuf {
    profile_dir.join("package.json.lock")
}

/// 锁内容（持有者 PID）是否表明持有者已退出：必须是正 PID，且该进程已不在。
pub(super) fn orphan_lock_should_clear(recorded: &str, has_exited: impl Fn(u32) -> bool) -> bool {
    recorded
        .trim()
        .parse::<u32>()
        .is_ok_and(|pid| pid != 0 && has_exited(pid))
}

/// 清掉由已退出进程留下的孤儿写锁，返回是否真的删除。
///
/// `dsh` 用 `wx` 独占创建做锁、等待方只轮询从不删除（库文档明确「孤儿恢复属于运维
/// 动作」）：安装子进程被强杀（取消 / 页面刷新 / 应用退出）后锁会永久留下，之后每次
/// 安装都要静默等到 deadline 才报 `atomic-write: timed out waiting for the writer
/// lock`。这里按 PID 存活做等价恢复——**持有者还活着就绝不碰**，所以并发安装不会互相
/// 踩；锁内容缺失或无法解析时同样不删（无法证明持有者已退出）。
pub(crate) fn clear_orphan_plugin_writer_lock(profile_dir: &Path) -> bool {
    let path = plugin_writer_lock_path(profile_dir);
    let Ok(recorded) = std::fs::read_to_string(&path) else {
        return false;
    };
    if !orphan_lock_should_clear(&recorded, plugin_process_has_exited) {
        return false;
    }
    if std::fs::remove_file(&path).is_err() {
        return false;
    }
    log::warn!(
        "removed orphan plugin writer lock ({}), holder {} already exited",
        path.display(),
        recorded.trim()
    );
    true
}

/// 跨进程写锁守卫：按 `dsh-atomic-write` 的 `<profile>/package.json.lock` 协议
/// 持有写锁，Drop 时释放。
pub(crate) struct PluginWriterLock {
    path: std::path::PathBuf,
}

impl Drop for PluginWriterLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 获取 profile 清单的跨进程写锁，供桌面壳直接改写 `package.json` 时使用。
///
/// 官方插件管理器和 `dsh plugin` 子进程都走 `withFileLock` 的同一把锁；桌面壳
/// 的读-改-写也必须持锁，否则并发切包时会把官方刚写入的清单覆盖回旧快照。
pub(crate) fn acquire_plugin_writer_lock(profile_dir: &Path) -> Result<PluginWriterLock, String> {
    let path = plugin_writer_lock_path(profile_dir);
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut delay = Duration::from_millis(20);
    loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                use std::io::Write;
                let guard = PluginWriterLock { path };
                let written = file
                    .write_all(format!("{}\n", std::process::id()).as_bytes())
                    .and_then(|()| file.sync_all());
                drop(file);
                written.map_err(|e| format!("PLUGIN_WRITER_LOCK_WRITE_FAILED: {e}"))?;
                return Ok(guard);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                take_over_exited_plugin_writer_lock(&path);
            }
            Err(error) => return Err(format!("PLUGIN_WRITER_LOCK_FAILED: {error}")),
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "PLUGIN_WRITER_LOCK_TIMEOUT: timed out waiting for {}",
                path.display()
            ));
        }
        std::thread::sleep(delay);
        delay = (delay * 2).min(Duration::from_millis(200));
    }
}

/// 接管已退出进程留下的写锁：认领文件 + 二次核对，避免误删竞争方刚拿到的锁。
pub(super) fn take_over_exited_plugin_writer_lock(path: &Path) -> bool {
    let Ok(record) = std::fs::read_to_string(path) else {
        return false;
    };
    if !orphan_lock_should_clear(&record, plugin_process_has_exited) {
        return false;
    }
    let Some(claim) = claim_takeover(path, &record) else {
        return false;
    };
    let still_stale = std::fs::read_to_string(path).ok().as_deref() == Some(record.as_str())
        && orphan_lock_should_clear(&record, plugin_process_has_exited);
    let removed = still_stale && std::fs::remove_file(path).is_ok();
    let _ = std::fs::remove_file(&claim);
    removed
}

/// 认领一次接管：认领文件记录持有者 PID，已退出持有者留下的认领可被回收。
pub(super) fn claim_takeover(path: &Path, record: &str) -> Option<std::path::PathBuf> {
    use std::io::Write;

    let claim = path.with_file_name(format!(
        "package.json.lock.takeover-{:016x}",
        lock_record_hash(record)
    ));
    for attempt in 0..2 {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&claim)
        {
            Ok(mut file) => {
                let _ = file
                    .write_all(format!("{}\n", std::process::id()).as_bytes())
                    .and_then(|()| file.sync_all());
                return Some(claim);
            }
            Err(error) if attempt == 0 && error.kind() == std::io::ErrorKind::AlreadyExists => {
                let Ok(owner) = std::fs::read_to_string(&claim) else {
                    return None;
                };
                if !orphan_lock_should_clear(&owner, plugin_process_has_exited) {
                    return None;
                }
                let _ = std::fs::remove_file(&claim);
            }
            Err(_) => return None,
        }
    }
    None
}

pub(super) fn lock_record_hash(record: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    record.hash(&mut hasher);
    hasher.finish()
}

