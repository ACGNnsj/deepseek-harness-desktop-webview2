use super::*;

pub(super) const HANDOFF_DIR: &str = "handoff";
pub(super) const HANDOFF_PREFIX: &str = ".installer-handoff-";
// 系统处理器可能异步读取安装包，且没有统一的完成回调。保留一周，供用户完成安装。
pub(super) const HANDOFF_RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
// 数量上限兜底：系统处理器读取安装包的窗口内至多一两份在途，超出按最旧回收，
// 防止反复拉起安装器时无界累积（issue #1722）。
pub(super) const HANDOFF_KEEP: usize = 2;
// 半成品年龄阈值：下载客户端有 DOWNLOAD_TIMEOUT_SECS 总时长上限且写块持续刷新
// mtime，超过该年龄的 `.installer-*.part` 只可能是进程被强杀或断电残留。
pub(super) const PART_RETENTION: Duration = Duration::from_secs(2 * DOWNLOAD_TIMEOUT_SECS);

/// 从安装包或交接副本文件名解析目标版本，无法归类时返回 `None`。
///
/// 同时覆盖缓存名（`Deepseek.Harness.Desktop_0.35.2_aarch64.dmg`）与交接名
/// （`.installer-handoff-0.35.2-AbCdEf.dmg`）：按 `_`/`-` 切段，取第一个能按
/// semver 解析的段。解析失败的文件不参与按版本回收，仅受数量上限约束。
pub(super) fn installer_file_version(name: &str) -> Option<semver::Version> {
    name.split(['_', '-'])
        .find_map(|part| semver::Version::parse(part).ok())
}

pub(super) fn remove_file_tolerant(path: &Path) {
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("UPDATE_PRUNE: failed to remove {}: {error}", path.display());
    }
}

pub(super) fn remove_installer_and_digest(path: &Path) {
    remove_file_tolerant(path);
    let _ = std::fs::remove_file(digest_path(path));
}

/// 就地替换不了的媒介不发起更新：系统包安装（非 deb/rpm 宿主，或当前二进制不归该
/// 家族的包管理）下载的任何格式都只会「另跑一份」，桌面条目仍指向旧版本，用户点完
/// 「立即更新」版本号没变。
///
/// 检查、下载、打开安装包三条入口都要先过这一步：只拦在 [`check`] 里时，直接调
/// `download_desktop_update` 的调用方仍会先下载并登记「待安装」，退出应用时又把这个
/// 白下的包拉起来。必须报错而不是返回 `Ok(None)`——后者会被读成「已是最新」。
pub(super) fn ensure_self_updatable() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if !self_updatable() {
        return Err(
            "UPDATE_MEDIA_UNSUPPORTED: current install cannot be replaced in place; update through the channel it was installed from"
                .to_string(),
        );
    }
    Ok(())
}

/// 安装包目录（AppData/updates，不存在则创建）
pub(super) fn updates_dir(app_handle: &AppHandle) -> Result<PathBuf, String> {
    let dir = app_handle
        .path()
        .app_data_dir()
        .map_err(|e| format!("UPDATE_DIR: {e}"))?
        .join(UPDATES_DIR);
    std::fs::create_dir_all(&dir).map_err(|e| format!("UPDATE_DIR: {e}"))?;
    Ok(dir)
}

pub(super) fn prune_installers_in_dir(
    dir: &std::path::Path,
    protected: &[PathBuf],
    current: Option<&semver::Version>,
) -> std::io::Result<()> {
    let root = dunce::canonicalize(dir)?;
    let protected: Vec<_> = protected
        .iter()
        .filter_map(|path| dunce::canonicalize(path).ok())
        .collect();
    let mut installers = Vec::new();
    for entry in std::fs::read_dir(&root)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let path = entry.path();
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(
            extension.as_str(),
            "exe" | "msi" | "dmg" | "appimage" | "deb" | "rpm"
        ) {
            continue;
        }
        let canonical = dunce::canonicalize(&path)?;
        if canonical.parent() != Some(root.as_path()) {
            continue;
        }
        let is_protected = protected.contains(&canonical);
        let version = entry.file_name().to_str().and_then(installer_file_version);
        // 版本不新于当前运行的缓存不可能再被更新流程复用（更新只针对更新的版本），
        // 升级完成后连等于当前版本的包一并回收（issue #1722）。
        if !is_protected
            && let (Some(version), Some(current)) = (version.as_ref(), current)
            && version <= current
        {
            remove_installer_and_digest(&path);
            continue;
        }
        installers.push((is_protected, entry.metadata()?.modified()?, path));
    }
    // 数量兜底：缓存只服务「最新版本的安装包已下载」判定，留最新一个即可。
    installers.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    for (protected, _, path) in installers.into_iter().skip(1) {
        if protected || dunce::canonicalize(&path)?.parent() != Some(root.as_path()) {
            continue;
        }
        remove_installer_and_digest(&path);
    }
    Ok(())
}

pub(super) fn prune_expired_handoffs(
    dir: &Path,
    now: SystemTime,
    current: Option<&semver::Version>,
) -> std::io::Result<()> {
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    }
    let mut retained = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with(HANDOFF_PREFIX) {
            continue;
        }
        let path = entry.path();
        let meta = match entry.metadata() {
            Ok(meta) if meta.is_file() => meta,
            Ok(_) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let version = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(installer_file_version);
        // 版本已不新于当前运行的交接副本：那次安装要么已完成（正在运行它）
        // 要么已被放弃，副本随即可删，不必再等保留期（issue #1722）。
        if let (Some(version), Some(current)) = (version.as_ref(), current)
            && version <= current
        {
            remove_file_tolerant(&path);
            continue;
        }
        retained.push((meta.modified()?, path));
    }
    retained.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    // 年龄保留期 + 数量上限双重回收。
    for (index, (modified, path)) in retained.into_iter().enumerate() {
        let expired = now
            .duration_since(modified)
            .is_ok_and(|age| age >= HANDOFF_RETENTION);
        if index >= HANDOFF_KEEP || expired {
            remove_file_tolerant(&path);
        }
    }
    Ok(())
}

/// 回收强杀/断电残留的下载半成品：正常失败由临时路径的丢弃兜底，只有进程被
/// 外部终止时 `.installer-*.part` 才会滞留。`.installer-download.lock` 是跨
/// 进程下载锁本体，不属于半成品，永不清理。
pub(super) fn prune_stale_parts(dir: &Path, now: SystemTime) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(".installer-") && name.ends_with(".part"))
        {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(meta) if meta.is_file() => meta,
            Ok(_) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if now
            .duration_since(meta.modified()?)
            .is_ok_and(|age| age >= PART_RETENTION)
        {
            remove_file_tolerant(&entry.path());
        }
    }
    Ok(())
}

pub(in crate::service::update) fn prune_old_installers(app_handle: &AppHandle) {
    let current = semver::Version::parse(&current_version()).ok();
    let mut protected: Vec<_> = super::super::pending::installer_path(app_handle)
        .into_iter()
        .collect();
    // nosemgrep
    if let Ok(executable) = std::env::current_exe() {
        protected.push(executable);
    }
    #[cfg(target_os = "linux")]
    if let Some(appimage) = std::env::var_os("APPIMAGE") {
        protected.push(PathBuf::from(appimage));
    }
    let result = updates_dir(app_handle).and_then(|dir| {
        if let Err(error) =
            prune_expired_handoffs(&dir.join(HANDOFF_DIR), SystemTime::now(), current.as_ref())
        {
            log::warn!("UPDATE_PRUNE: failed to clean installer handoffs: {error}");
        }
        if let Err(error) = prune_stale_parts(&dir, SystemTime::now()) {
            log::warn!("UPDATE_PRUNE: failed to clean stale installer parts: {error}");
        }
        prune_installers_in_dir(&dir, &protected, current.as_ref())
            .map_err(|error| error.to_string())
    });
    if let Err(error) = result {
        log::warn!("UPDATE_PRUNE: failed to clean old installers: {error}");
    }
}

/// 安装包存放路径（AppData/updates/<asset_name>）
pub(super) fn installer_path(app_handle: &AppHandle, asset_name: &str) -> Result<PathBuf, String> {
    Ok(updates_dir(app_handle)?.join(asset_name))
}
