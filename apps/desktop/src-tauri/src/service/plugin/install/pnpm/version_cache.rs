//! `pnpm --version` 主版本的磁盘轻量缓存：按 `(canonical path, len, mtime)` 识别
//! 用户 pnpm，文件身份变化即自动失效。纯 best-effort，读写异常绝不阻断启动。

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::config::PnpmVersionIdentity;
use crate::config::PNPM_VERSION_CACHE_FILE;

const MAX_CACHE_BYTES: usize = 4096;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct DiskEntry {
    path: PathBuf,
    len: u64,
    mtime_nanos: u64,
    major: u32,
}

fn identity_matches(entry: &DiskEntry, key: &PnpmVersionIdentity) -> bool {
    entry.path == key.0
        && entry.len == key.1
        && key
            .2
            .duration_since(SystemTime::UNIX_EPOCH)
            .ok()
            .is_some_and(|elapsed| u64::try_from(elapsed.as_nanos()).ok() == Some(entry.mtime_nanos))
}

/// 命中磁盘缓存且身份一致时返回已记录的主版本。
pub(super) fn load_disk_pnpm_major(
    cache_file: Option<&Path>,
    key: &PnpmVersionIdentity,
) -> Option<u32> {
    let file = cache_file?;
    let raw = std::fs::read(file).ok()?;
    if raw.len() > MAX_CACHE_BYTES {
        return None;
    }
    let entry: DiskEntry = serde_json::from_slice(&raw).ok()?;
    identity_matches(&entry, key).then_some(entry.major)
}

/// 只在探测确定成功时落盘；临时写入 + 同目录 rename，避免半截缓存。
pub(super) fn save_disk_pnpm_major(
    cache_file: Option<&Path>,
    key: &PnpmVersionIdentity,
    major: u32,
) {
    let Some(file) = cache_file else {
        return;
    };
    let Some(parent) = file.parent() else {
        return;
    };
    let Some(mtime_nanos) = key
        .2
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_nanos()).ok())
    else {
        return;
    };
    let entry = DiskEntry {
        path: key.0.clone(),
        len: key.1,
        mtime_nanos,
        major,
    };
    let Ok(bytes) = serde_json::to_vec(&entry) else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let temp = parent.join(format!("{PNPM_VERSION_CACHE_FILE}.tmp-{}", std::process::id()));
    if std::fs::write(&temp, bytes).is_err() {
        return;
    }
    // Windows 上 rename 不覆盖既有目标；先删旧文件，失败只记 debug，缓存可重建。
    let _ = std::fs::remove_file(file);
    if let Err(error) = std::fs::rename(&temp, file) {
        log::debug!("failed to persist pnpm version cache: {error}");
        let _ = std::fs::remove_file(&temp);
    }
}

/// 供测试构造指定身份的磁盘缓存条目。
#[cfg(test)]
pub(super) fn write_disk_cache_for(
    file: &Path,
    key: &PnpmVersionIdentity,
    major: u32,
) -> Result<(), String> {
    let elapsed = key
        .2
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|error| error.to_string())?;
    let mtime_nanos = u64::try_from(elapsed.as_nanos()).map_err(|error| error.to_string())?;
    let entry = DiskEntry {
        path: key.0.clone(),
        len: key.1,
        mtime_nanos,
        major,
    };
    let bytes = serde_json::to_vec(&entry).map_err(|error| error.to_string())?;
    std::fs::write(file, bytes).map_err(|error| error.to_string())
}
