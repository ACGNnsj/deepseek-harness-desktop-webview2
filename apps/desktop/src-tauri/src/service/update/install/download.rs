use super::*;

/// 检查是否有桌面端新版本。
#[derive(Debug, Clone, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DesktopUpdateInfo {
    /// 最新可用版本号（无 `v` 前缀）
    pub version: String,
    /// 当前已安装版本号（无 `v` 前缀）
    pub current_version: String,
    pub tag: String,
    pub published_at: String,
    pub url: String,
    pub asset_name: String,
    pub path: String,
    pub downloaded: bool,
}

/// 检查是否有新版本可用（含安装包是否已下载）
pub async fn check(app_handle: &AppHandle) -> Result<Option<DesktopUpdateInfo>, String> {
    let prep_app = app_handle.clone();
    tokio::task::spawn_blocking(move || {
        ensure_self_updatable()?;
        prune_old_installers(&prep_app);
        Ok::<(), String>(())
    })
    .await
    .map_err(|e| format!("UPDATE_CHECK_TASK: {e}"))??;
    match fetch_latest_release(app_handle).await? {
        None => Ok(None),
        Some(r) => {
            let path = installer_path(app_handle, &r.asset_name)?;
            let cache_path = path.clone();
            let expected = r.digest.clone();
            let downloaded = tokio::task::spawn_blocking(move || {
                cached_installer_is_ready(&cache_path, expected.as_deref())
            })
            .await
            .unwrap_or(false);
            Ok(Some(DesktopUpdateInfo {
                version: r.version,
                current_version: current_version(),
                tag: r.tag,
                published_at: r.published_at,
                url: r.url,
                asset_name: r.asset_name,
                path: path.to_string_lossy().into_owned(),
                downloaded,
            }))
        }
    }
}

/// 下载进度载荷（前端进度条展示）
#[derive(Clone, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DesktopDownloadProgress {
    pub percentage: f64,
    pub downloaded: u64,
    pub total: u64,
    /// 附加提示（如切换下载源），无提示时为 None
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// 从单个下载源流式下载安装包到临时文件；失败时清理半成品（避免残留
/// 部分字节被误判为「已下载」）。
pub(super) async fn download_from_source(
    client: &reqwest::Client,
    url: &str,
    tmp: &std::path::Path,
    emit: &impl Fn(DesktopDownloadProgress),
) -> Result<(), String> {
    log::info!("Downloading desktop installer from {}", url);
    let res = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("UPDATE_DOWNLOAD: {e}"))?
        .error_for_status()
        .map_err(|e| format!("UPDATE_DOWNLOAD: {e}"))?;

    let total = res.content_length().unwrap_or(0);
    let tmp_path = tmp.to_path_buf();
    let mut file = tokio::task::spawn_blocking(move || {
        std::fs::File::create(&tmp_path).map_err(|e| format!("UPDATE_FILE: {e}"))
    })
    .await
    .map_err(|e| format!("UPDATE_FILE: {e}"))??;

    let mut downloaded: u64 = 0;
    let mut stream = res.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("UPDATE_DOWNLOAD: {e}"))?;
        let chunk_len = chunk.len() as u64;
        file = tokio::task::spawn_blocking(move || {
            use std::io::Write;
            file.write_all(&chunk)
                .map_err(|e| format!("UPDATE_FILE: {e}"))?;
            Ok::<std::fs::File, String>(file)
        })
        .await
        .map_err(|e| format!("UPDATE_FILE: {e}"))??;
        downloaded += chunk_len;
        let pct = if total > 0 {
            (downloaded as f64 / total as f64) * 100.0
        } else {
            0.0
        };
        emit(DesktopDownloadProgress {
            percentage: pct,
            downloaded,
            total,
            message: None,
        });
    }
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        file.flush().map_err(|e| format!("UPDATE_FILE: {e}"))
    })
    .await
    .map_err(|e| format!("UPDATE_FILE: {e}"))??;
    Ok(())
}

/// 安装包下载客户端：长超时（安装包可达数百 MB，慢镜像需要更久），
/// 与检查更新用的 5s `http_client()` 区分。
pub(super) fn download_client(app_handle: &AppHandle) -> Result<reqwest::Client, String> {
    config::proxy::http_client(
        app_handle,
        config::proxy::HttpClientConfig {
            user_agent: "deepseek-harness-desktop",
            timeout: Some(Duration::from_secs(DOWNLOAD_TIMEOUT_SECS)),
            connect_timeout: Some(Duration::from_secs(15)),
            read_timeout: None,
        },
    )
    .map_err(|e| format!("UPDATE_CLIENT: {e}"))
}

/// 组装安装包下载源列表：用户代理站 → 官方 GitHub 直连 → （存在可信摘要时）内置镜像。
///
/// 安全策略：第三方代理站没有独立信任根，仅在其内容可被 SHA-256 校验（摘要已取得）
/// 时才提供兜底；否则只允许官方直连，宁可在官方不可用时失败，也不冒投毒风险。
pub(super) fn download_sources(release: &LatestRelease, mirrors: &[String]) -> Vec<String> {
    let mut urls = Vec::new();
    if release.digest.is_some() {
        for base in mirrors {
            push_source(&mut urls, format!("{base}{}", release.url));
        }
    }
    push_source(&mut urls, release.url.clone());
    if release.digest.is_some() {
        for url in config::mirror_download_urls(&release.url) {
            push_source(&mut urls, url);
        }
    }
    urls
}

pub(super) fn push_source(urls: &mut Vec<String>, url: String) {
    if !urls.iter().any(|existing| existing == &url) {
        urls.push(url);
    }
}

/// 为下载完成的安装包补充可执行权限（Linux AppImage 必需）。
///
/// 下载时 `File::create` 默认生成 `0644`，AppImage 经 `xdg-open` / 直接执行时
/// 需要可执行位，否则表现为「下载成功但无法打开安装包」（issue #79）。这里
/// 在安装包落到最终路径后再补充 `0755`，Linux 上天然生效；macOS 一并设置
/// 无害；Windows 无此概念，忽略。
#[cfg(unix)]
pub(super) fn ensure_installer_executable(path: &std::path::Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)
        .map_err(|e| format!("UPDATE_FILE: {e}"))?
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).map_err(|e| format!("UPDATE_FILE: {e}"))?;
    Ok(())
}

/// 流式校验安装包文件的 SHA-256。
///
/// 安装包可达数百 MB，先 `std::fs::read` 整块读进内存再校验会翻倍占用内存；
/// 这里按块流式喂给 `Sha256`，完成时仅保留 32 字节摘要。摘要格式接受
/// `sha256:<64hex>` 或裸 `<64hex>`（统一转小写比较）。
pub(super) fn verify_installer_sha256(path: &Path, expected: &str) -> Result<String, String> {
    let expected = expected
        .strip_prefix("sha256:")
        .unwrap_or(expected)
        .trim()
        .to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("INTEGRITY_METADATA_INVALID: expected SHA-256 is invalid".to_string());
    }
    let actual = installer_sha256(path)?;
    if actual != expected {
        return Err(format!(
            "INTEGRITY_CHECK_FAILED: SHA-256 mismatch, expected {expected}, got {actual}"
        ));
    }
    Ok(actual)
}

pub(super) fn installer_sha256(path: &Path) -> Result<String, String> {
    use sha2::Digest;
    use std::io::Read;
    if !std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0) {
        return Err("INTEGRITY_CHECK_FAILED: installer is empty or not a regular file".to_string());
    }
    let mut file = std::fs::File::open(path).map_err(|e| format!("UPDATE_FILE: {e}"))?;
    let mut hasher = sha2::Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("UPDATE_FILE: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

pub(super) fn digest_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".sha256");
    PathBuf::from(name)
}

pub(super) fn read_installer_digest(path: &Path) -> Result<String, String> {
    let digest = digest_path(path);
    if !std::fs::symlink_metadata(&digest).is_ok_and(|meta| meta.is_file() && meta.len() == 64) {
        return Err("UPDATE_CACHE_UNVERIFIED: installer has no recorded SHA-256".to_string());
    }
    let digest = std::fs::read_to_string(digest)
        .map_err(|e| format!("UPDATE_CACHE_UNVERIFIED: cannot read recorded SHA-256: {e}"))?;
    if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(
            "UPDATE_CACHE_UNVERIFIED: installer has an invalid recorded SHA-256".to_string(),
        );
    }
    Ok(digest)
}

pub(super) fn cached_installer_is_ready(path: &Path, expected: Option<&str>) -> bool {
    let Ok(digest) = read_installer_digest(path) else {
        return false;
    };
    if let Some(expected) = expected
        && !digest.eq_ignore_ascii_case(expected.strip_prefix("sha256:").unwrap_or(expected))
    {
        return false;
    }
    verify_installer_sha256(path, &digest).is_ok()
}

pub(super) fn write_installer_digest(path: &Path, digest: &str) -> Result<(), String> {
    use std::io::Write;
    let parent = path
        .parent()
        .ok_or("UPDATE_FILE: installer has no parent directory")?;
    let mut staging = tempfile::Builder::new()
        .prefix(".installer-")
        .suffix(".part")
        .tempfile_in(parent)
        .map_err(|e| format!("UPDATE_FILE: {e}"))?;
    staging
        .write_all(digest.as_bytes())
        .map_err(|e| format!("UPDATE_FILE: {e}"))?;
    staging
        .persist(digest_path(path))
        .map_err(|e| format!("UPDATE_FILE: {e}"))?;
    Ok(())
}

/// 下载桌面端安装包；已下载则直接返回。
///
/// 下载期间通过 `desktop-update-progress` 事件推送进度；完成后返回
/// `DesktopUpdateInfo`（path/downloaded 已更新）。
///
/// 下载源策略：先取 `expanded_assets` 页面的 SHA-256 摘要作为完整性凭据，再
/// 选择下载源——**镜像兜底（GitHub 代理镜像）仅在已取得可信摘要时才可使用**，否则
/// 宁可失败，防止第三方镜像投毒未被察觉；官方 GitHub 直连在摘要缺失时仍可
/// 按旧行为下载（兼容早期未填摘要的发布），下载后若有摘要则强制校验。
pub async fn download(app_handle: &AppHandle) -> Result<DesktopUpdateInfo, String> {
    // 副作用之前就拒绝：这里之后要么复用已落盘的包，要么开始下载并登记「待安装」。
    tokio::task::spawn_blocking(ensure_self_updatable)
        .await
        .map_err(|e| format!("UPDATE_CHECK_TASK: {e}"))??;
    let release = fetch_latest_release(app_handle)
        .await?
        .ok_or_else(|| "UPDATE_NONE".to_string())?;
    let path = installer_path(app_handle, &release.asset_name)?;
    let client = download_client(app_handle)?;
    let mirrors = super::super::mirror_bases(app_handle);
    download_installer(
        &ensure_services(app_handle).download,
        &client,
        &release,
        &mirrors,
        &path,
        |progress| {
            let _ = crate::bridge::events::emit(&(*app_handle).clone(), crate::bridge::events::DesktopUpdateProgress(progress));
        },
    )
    .await?;
    let pending_app = app_handle.clone();
    let pending_path = path.clone();
    let pending_version = release.version.clone();
    if let Err(e) = tokio::task::spawn_blocking(move || {
        super::super::pending::set(&pending_app, Some((pending_path.as_path(), &pending_version)));
    })
    .await
    {
        log::warn!("UPDATE_PENDING: failed to record pending installer: {e}");
    }
    Ok(DesktopUpdateInfo {
        version: release.version,
        current_version: current_version(),
        tag: release.tag,
        published_at: release.published_at,
        url: release.url,
        asset_name: release.asset_name,
        path: path.to_string_lossy().into_owned(),
        downloaded: true,
    })
}

pub(super) async fn download_installer(
    services: &DownloadServices,
    client: &reqwest::Client,
    release: &LatestRelease,
    mirrors: &[String],
    path: &std::path::Path,
    emit: impl Fn(DesktopDownloadProgress),
) -> Result<(), String> {
    let download_guard = services.update_download_lock.clone().lock_owned().await;
    let parent = path
        .parent()
        .ok_or("UPDATE_FILE: installer has no parent directory")?;
    let lock_path = parent.join(".installer-download.lock");
    let download_lock = tokio::task::spawn_blocking(move || {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| format!("UPDATE_LOCK: {e}"))
    })
    .await
    .map_err(|e| format!("UPDATE_LOCK: {e}"))??;
    loop {
        match download_lock.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(format!("UPDATE_LOCK: {error}"));
            }
        }
    }
    let parent_owned = parent.to_path_buf();
    let path_owned = path.to_path_buf();
    let expected_digest = release.digest.clone();
    let asset_name = release.asset_name.clone();
    let (download_guard, download_lock, maybe_tmp) = tokio::task::spawn_blocking(move || {
        match std::fs::read_dir(&parent_owned) {
            Ok(entries) => {
                for entry in entries {
                    let entry = match entry {
                        Ok(entry) => entry,
                        Err(error) => {
                            log::warn!("Failed to inspect installer cache entry: {error}");
                            continue;
                        }
                    };
                    let name = entry.file_name();
                    if !name.to_str().is_some_and(|name| {
                        name.starts_with(".installer-") && name.ends_with(".part")
                    }) {
                        continue;
                    }
                    match entry.file_type() {
                        Ok(kind) if kind.is_file() => {
                            if let Err(error) = std::fs::remove_file(entry.path()) {
                                log::warn!(
                                    "Failed to remove stale installer part {}: {error}",
                                    entry.path().display()
                                );
                            }
                        }
                        Ok(_) => {}
                        Err(error) => log::warn!(
                            "Failed to inspect installer cache entry {}: {error}",
                            entry.path().display()
                        ),
                    }
                }
            }
            Err(error) => log::warn!(
                "Failed to read installer cache {}: {error}",
                parent_owned.display()
            ),
        }
        match std::fs::symlink_metadata(&path_owned) {
            Ok(_) => {
                let verified = expected_digest
                    .map_or_else(|| read_installer_digest(&path_owned), Ok)
                    .and_then(|expected| verify_installer_sha256(&path_owned, &expected));
                match verified {
                    Ok(digest) => {
                        write_installer_digest(&path_owned, &digest)?;
                        return Ok::<_, String>((download_guard, download_lock, None));
                    }
                    Err(error) => log::warn!(
                        "Discarding unusable installer cache for {asset_name}: {error}"
                    ),
                }
                std::fs::remove_file(&path_owned).map_err(|e| format!("UPDATE_FILE: {e}"))?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("UPDATE_FILE: {error}")),
        }
        let tmp = tempfile::Builder::new()
            .prefix(".installer-")
            .suffix(".part")
            .tempfile_in(&parent_owned)
            .map_err(|e| format!("UPDATE_FILE: {e}"))?
            .into_temp_path();
        Ok((download_guard, download_lock, Some(tmp)))
    })
    .await
    .map_err(|e| format!("UPDATE_VERIFY_TASK: {e}"))??;
    let Some(tmp) = maybe_tmp else {
        return Ok(());
    };
    // 用户代理站 → 官方直连 → （可选）内置代理镜像。安装包无 SHA-256 元数据，切换源时
    // 丢弃上一源的部分字节从头下载，避免混用两个源的字节流。
    // 安全策略：第三方代理站要求已有可信摘要，否则不提供（宁可失败）。
    let urls = download_sources(release, mirrors);
    if urls.len() == 1 {
        log::warn!(
            "No SHA-256 digest available for {}, mirror fallback disabled",
            release.asset_name
        );
    }
    let mut last_err = String::new();
    for (index, url) in urls.iter().enumerate() {
        if index > 0 {
            // 走镜像仅在存在可信摘要时发生（见上方 urls 组装）
            let host = reqwest::Url::parse(url)
                .ok()
                .and_then(|parsed| parsed.host_str().map(|h| h.to_string()))
                .unwrap_or_else(|| url.clone());
            log::warn!(
                "Primary desktop update source failed, switching to fallback: {}",
                url
            );
            emit(DesktopDownloadProgress {
                percentage: 0.0,
                downloaded: 0,
                total: 0,
                message: Some(format!("主下载源不可用，已切换备用源重试（{host}）")),
            });
        }
        match download_from_source(client, url, &tmp, &emit).await {
            Ok(()) => {
                last_err.clear();
                break;
            }
            Err(e) => last_err = e,
        }
    }
    if !last_err.is_empty() {
        return Err(format!(
            "UPDATE_DOWNLOAD: {last_err}（已尝试 {} 个下载源）",
            urls.len()
        ));
    }

    // 完整性校验与原子落盘：摘要存在（镜像路径必有）则强制校验，校验失败即拒绝，
    // 不保留为可安装文件，也不能被 open_installer 打开。两把下载锁随闭包持有至落盘完成。
    let final_path = path.to_path_buf();
    let expected_digest = release.digest.clone();
    tokio::task::spawn_blocking(move || {
        let _locks = (download_guard, download_lock);
        let digest = match expected_digest.as_deref() {
            Some(expected) => verify_installer_sha256(&tmp, expected),
            None => installer_sha256(&tmp),
        }
        .map_err(|e| format!("UPDATE_DOWNLOAD: {e}"))?;

        #[cfg(unix)]
        ensure_installer_executable(&tmp)?;
        tmp.persist_noclobber(&final_path)
            .map_err(|e| format!("UPDATE_FILE: {e}"))?;
        write_installer_digest(&final_path, &digest)
    })
    .await
    .map_err(|e| format!("UPDATE_DOWNLOAD: {e}"))?
}
