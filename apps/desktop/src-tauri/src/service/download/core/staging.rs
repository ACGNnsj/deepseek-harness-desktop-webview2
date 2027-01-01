use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::service::download::ProgressTracker;
use crate::service::download::utils::flatten_directory;
use tauri::Runtime;

/// 统计目录总字节数（不跟随符号链接，读不到的条目按 0 计），供一键清理预览与回执使用。
pub(crate) fn dir_size_bytes(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(entry.path());
            } else if !file_type.is_symlink() {
                // 符号链接不跟随：统计口径与删除一致，目标不在本目录内。
                total += entry.metadata().map_or(0, |m| m.len());
            }
        }
    }
    total
}

/// 删除目录并等待 Windows 文件锁释放。
///
/// 结束 dsh/node 进程后，加载进内存的 DLL 句柄不会立即释放，删除目录可能
/// 短暂失败（os error 32）。这里轮询等待，最长约 10 秒。
///
/// # 性能
/// 锁等待期间用 `tokio::time::sleep` 让出异步运行时，而不是阻塞占用一个
/// Tokio worker：安装流程的进度事件与其它异步任务（健康检查、日志轮转）
/// 不会因一次长锁等待而被一并冻结。
pub(crate) async fn remove_dir_with_retry(dest: &Path) -> bool {
    const MAX_ATTEMPTS: u32 = 40;
    const RETRY_DELAY: Duration = Duration::from_millis(250);

    for attempt in 1..=MAX_ATTEMPTS {
        let target = dest.to_path_buf();
        let result = tokio::task::spawn_blocking(move || fs::remove_dir_all(&target))
            .await
            .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));
        match result {
            Ok(()) => return true,
            Err(e) => {
                if attempt < MAX_ATTEMPTS {
                    log::warn!(
                        "Failed to clean {:?} (attempt {}/{}), file may be locked: {}",
                        dest,
                        attempt,
                        MAX_ATTEMPTS,
                        e
                    );
                    tokio::time::sleep(RETRY_DELAY).await;
                } else {
                    log::error!(
                        "Failed to clean {:?} after {} attempts: {}",
                        dest,
                        MAX_ATTEMPTS,
                        e
                    );
                }
            }
        }
    }
    false
}

async fn remove_path_if_exists(path: &Path) -> Result<(), String> {
    let probe = path.to_path_buf();
    let is_dir = tokio::task::spawn_blocking(move || {
        if !probe.exists() {
            Ok(false)
        } else if probe.is_dir() {
            Ok(true)
        } else {
            fs::remove_file(&probe).map(|()| false)
        }
    })
    .await
    .map_err(|e| format!("INSTALL_PATH_REMOVE_FAILED: {}: {e}", path.display()))?
    .map_err(|e| format!("INSTALL_PATH_REMOVE_FAILED: {}: {e}", path.display()))?;

    if is_dir {
        if remove_dir_with_retry(path).await {
            Ok(())
        } else {
            Err(format!(
                "INSTALL_PATH_LOCKED: cannot remove {}",
                path.display()
            ))
        }
    } else {
        Ok(())
    }
}

/// 重试式重命名：等待 Windows 文件锁释放（os error 32 随进程句柄释放而消失）。
///
/// 结束 dsh/node 进程树后，子进程加载进内存的 DLL 句柄释放存在短暂滞后
/// （与 remove_dir_with_retry 相同的场景），紧跟其后的目录重命名可能一次失败。
/// 这里轮询重试，最长约 30 秒；除进程句柄外，Windows 杀毒/索引服务也可能
/// 在大规模解压后短暂持有目录句柄，10 秒窗口不足以等待其释放。
/// 重试仍失败才返回底层错误交由调用方映射。
pub(crate) async fn rename_with_retry(from: &Path, to: &Path) -> Result<(), std::io::Error> {
    const MAX_ATTEMPTS: u32 = 60;
    const RETRY_DELAY: Duration = Duration::from_millis(500);

    for attempt in 1..=MAX_ATTEMPTS {
        let src = from.to_path_buf();
        let dst = to.to_path_buf();
        let result = tokio::task::spawn_blocking(move || fs::rename(&src, &dst))
            .await
            .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));
        match result {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(e),
            Err(e) if attempt < MAX_ATTEMPTS => {
                log::warn!(
                    "Rename {:?} -> {:?} failed (attempt {attempt}/{MAX_ATTEMPTS}), file may be locked: {e}",
                    from,
                    to
                );
                tokio::time::sleep(RETRY_DELAY).await;
            }
            Err(e) if e.raw_os_error() == Some(32) => {
                return Err(std::io::Error::new(
                    e.kind(),
                    format!(
                        "{e}; end node.exe processes still using the core directory in Task Manager or restart Windows, then retry"
                    ),
                ));
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!("rename_with_retry loop always returns")
}

/// 将已经完整解压并验证结构的临时目录切换为正式目录；切换失败时恢复旧版本。
pub(crate) async fn commit_staged_install(
    staging: &Path,
    dest: &Path,
    backup: &Path,
) -> Result<(), String> {
    // 上次若恰好在“旧目录改名为备份”后崩溃，先恢复旧版本再进行本次切换。
    if !dest.exists() && backup.exists() {
        rename_with_retry(backup, dest).await.map_err(|e| {
            format!(
                "INSTALL_RECOVERY_FAILED: {} -> {}: {e}",
                backup.display(),
                dest.display()
            )
        })?;
    }
    remove_path_if_exists(backup).await?;
    let had_previous = dest.exists();
    if had_previous {
        rename_with_retry(dest, backup).await.map_err(|e| {
            format!(
                "INSTALL_BACKUP_FAILED: {} -> {}: {e}",
                dest.display(),
                backup.display()
            )
        })?;
    }
    if let Err(e) = rename_with_retry(staging, dest).await {
        if had_previous && let Err(recovery) = rename_with_retry(backup, dest).await {
            return Err(format!(
                "INSTALL_RECOVERY_FAILED: {staging:?} -> {dest:?}: {e}; {backup:?} -> {dest:?}: {recovery}"
            ));
        }
        return Err(format!(
            "INSTALL_COMMIT_FAILED: {} -> {}: {e}",
            staging.display(),
            dest.display()
        ));
    }
    if had_previous && let Err(e) = remove_path_if_exists(backup).await {
        // 新版本已经切换成功，备份清理失败不应把成功安装误报为失败。
        log::warn!("Failed to remove previous installation backup: {e}");
    }
    Ok(())
}

/// 固定备份目录名：与 `ensure_extract` / pkg 目录发布的提交路径共用，崩溃恢复依赖该命名。
pub(crate) fn install_backup_path(dest: &Path) -> PathBuf {
    let parent = dest.parent().unwrap_or(Path::new("."));
    let leaf = dest
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("package");
    parent.join(format!(".{leaf}.backup"))
}

/// 恢复在 `dest -> backup` 之后、`staging -> dest` 之前中断的槽位安装。
///
/// 只依赖本地固定备份目录，不联网、不下载；与安装提交共用目标槽位的互斥锁。
pub(crate) async fn recover_interrupted_commit(dest: &Path) -> Result<bool, String> {
    let backup = install_backup_path(dest);
    if dest.exists() || !backup.exists() {
        return Ok(false);
    }
    let lock = slot_lock(dest);
    let _slot = lock.lock().await;
    if dest.exists() || !backup.exists() {
        return Ok(false);
    }
    rename_with_retry(&backup, dest).await.map_err(|error| {
        format!(
            "INSTALL_RECOVERY_FAILED: {} -> {}: {error}",
            backup.display(),
            dest.display()
        )
    })?;
    Ok(true)
}

/// 同一 dest 的安装锁。
///
/// 暂存目录与备份目录都按 dest 的叶子名派生，同进程内并发安装同一个核心时，
/// 后一次开头的清理会删掉前一次已写好的文件，前一次随后把残缺树 rename 进
/// 正式槽位（issue #1610）。锁按 dest 路径收敛，不同核心之间互不阻塞。
pub(crate) fn slot_lock(dest: &Path) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let mut locks = LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    Arc::clone(locks.entry(dest.to_path_buf()).or_default())
}

/// 每次安装唯一的编号：暂存目录名只带 pid 只能区分进程，同进程内的两次安装
/// 仍会撞在同一个目录上（issue #1610）。
fn install_seq() -> u64 {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

pub(super) fn staging_path(parent: &Path, leaf: &str) -> PathBuf {
    parent.join(format!(
        ".{leaf}.installing-{}-{}",
        std::process::id(),
        install_seq()
    ))
}

/// 清掉同一 dest 上次崩溃遗留的暂存目录。
///
/// 暂存目录名每次安装都不同，崩溃后不会再有下一次安装顺手复用并清理它，
/// 不扫一遍就会一直占着几百 MB。调用方持有该 dest 的安装锁，不会误删正在
/// 写入的目录。清理失败只留告警：本次安装用的是新目录，旧目录删不掉不该
/// 让整次安装失败。
pub(super) async fn remove_stale_staging(parent: &Path, leaf: &str) {
    let prefix = format!(".{leaf}.installing-");
    let scan_parent = parent.to_path_buf();
    let stale_paths = match tokio::task::spawn_blocking(move || {
        let entries = match fs::read_dir(&scan_parent) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(error) => {
                log::warn!(
                    "Failed to scan {} for stale staging directories: {error}",
                    scan_parent.display()
                );
                return Vec::new();
            }
        };
        let mut matches = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) if entry.file_name().to_string_lossy().starts_with(&prefix) => {
                    matches.push(entry.path());
                }
                Ok(_) => {}
                Err(error) => log::warn!("Failed to read a directory entry: {error}"),
            }
        }
        matches
    })
    .await
    {
        Ok(paths) => paths,
        Err(error) => {
            log::warn!(
                "Failed to scan {} for stale staging directories: {error}",
                parent.display()
            );
            return;
        }
    };
    for path in stale_paths {
        if let Err(error) = remove_path_if_exists(&path).await {
            log::warn!("Failed to clean stale staging directory: {error}");
        }
    }
}

/// 确保解压文件到指定目录
///
/// # 参数
/// - `tracker`: 进度追踪器
/// - `name`: 文件名
/// - `buffer`: 压缩文件内容
/// - `dest`: 解压目标目录
///
/// # 返回
/// 成功返回 `Ok(())`，失败返回错误信息
pub async fn ensure_extract<'a, R: Runtime>(
    tracker: &'a ProgressTracker<'a, R>,
    name: String,
    buffer: Vec<u8>,
    dest: PathBuf,
) -> Result<(), String> {
    log::info!("Starting file extraction: {} -> {:?}", name, dest);
    // 始终先落到同盘临时路径，全部成功后再原子切换，避免更新失败破坏旧版本。
    let lock = slot_lock(&dest);
    let _slot = lock.lock().await;

    let parent = dest.parent().unwrap_or(Path::new(".")).to_path_buf();
    let leaf = dest
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("package")
        .to_string();
    let staging = staging_path(&parent, &leaf);
    let backup = install_backup_path(&dest);
    remove_stale_staging(&parent, &leaf).await;

    let result = stage_and_publish(tracker, &name, buffer, &staging, &dest, &backup).await;
    if result.is_err()
        && let Err(error) = remove_path_if_exists(&staging).await
    {
        // 暂存目录名唯一，失败后不会有下一次安装顺手清掉它，必须自己收尾。
        log::warn!("Failed to clean staging directory after a failed install: {error}");
    }
    result
}

/// 把归档解压到 `staging`，全部成功后才切换到 `dest`：任何一步失败都直接返回
/// 错误，绝不进入 publish 分支（issue #1610）。
async fn stage_and_publish<'a, R: Runtime>(
    tracker: &'a ProgressTracker<'a, R>,
    name: &str,
    buffer: Vec<u8>,
    staging: &Path,
    dest: &Path,
    backup: &Path,
) -> Result<(), String> {
    // 解压是 CPU + 磁盘密集工作，放到阻塞线程池，避免冻结异步运行时上的
    // 进度事件、健康检查与其它异步任务；目录切换仍在异步侧完成。
    let staging_for_extract = staging.to_path_buf();
    let name = name.to_string();
    let extracted = tauri::async_runtime::spawn_blocking(move || {
        let result = crate::service::download::extractor::extract_entries(&name, &buffer, &staging_for_extract)?;
        // 处理解压后的"套娃"文件夹
        log::debug!("Flattening directory structure");
        flatten_directory(&staging_for_extract).map_err(|e| {
            log::error!("Failed to flatten directory: {}", e);
            e.to_string()
        })?;
        // 权限修复与隔离属性移除 (仅限 Unix/macOS)
        #[cfg(unix)]
        {
            use crate::service::download::utils::fix_recursive_permissions;
            // 递归赋予可执行权限 (755)
            log::debug!("Fixing file permissions");
            fix_recursive_permissions(&staging_for_extract).map_err(|e| {
                log::error!("Failed to fix permissions: {}", e);
                format!("Failed to fix permissions: {}", e)
            })?;
            // macOS 移除 quarantine 属性
            #[cfg(target_os = "macos")]
            {
                use std::process::Command;
                log::debug!("Removing macOS quarantine attribute");
                if let Some(path_str) = staging_for_extract.to_str() {
                    let _ = Command::new("xattr").args(["-cr", path_str]).output();
                }
            }
        }
        Ok::<_, String>(result)
    })
    .await
    .map_err(|error| format!("EXTRACT_WORKER_FAILED: {error}"))??;
    if extracted.is_archive {
        tracker.update(
            100.0,
            "已解压 100.0%".to_string(),
            format!("Extracted {} files", extracted.written.files),
        );
        log::debug!(
            "Extracted {} entries ({} files, {} directories)",
            extracted.written.total(),
            extracted.written.files,
            extracted.written.dirs
        );
    } else {
        tracker.update(
            100.0,
            "Written: 100%".into(),
            format!("File written: {}", staging.display()),
        );
    }

    commit_staged_install(staging, dest, backup).await?;
    Ok(())
}
