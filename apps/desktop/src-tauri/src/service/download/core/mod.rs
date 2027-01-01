//! 文件下载（断点续传 + 多源回退）、SHA-256 完整性校验与原子解压落盘。
//! GitHub 发行版元数据与更新判定见 [`super::github`]。

use crate::app_services::{DownloadServices, ensure_services};
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::Duration;

use crate::service::download::ProgressTracker;
use tauri::{Manager, Runtime};

mod staging;
#[cfg(test)]
mod tests;

pub use staging::ensure_extract;
pub(crate) use staging::{
    commit_staged_install, dir_size_bytes, install_backup_path, recover_interrupted_commit,
    remove_dir_with_retry, rename_with_retry, slot_lock,
};
#[cfg(test)]
use staging::{remove_stale_staging, staging_path};

/// 下载完成时按缓冲区地址登记已算好的 SHA-256：哈希在分片到达时同步累进，
/// 校验阶段不再对整包做第二遍 CPU 扫描。非下载路径传入的缓冲区查不到记录，
/// `verify_sha256` 自动退回整包计算。
/// 下载文件到内存
///
/// # 参数
/// - `tracker`: 进度追踪器
/// - `url`: 要下载的文件 URL
///
/// # 返回
/// 成功返回文件内容 `Ok(Vec<u8>)`，失败返回错误信息
pub async fn download_file<'a, R: Runtime>(
    tracker: &'a ProgressTracker<'a, R>,
    url: String,
) -> Result<Vec<u8>, String> {
    download_file_from_sources(tracker, vec![url]).await
}

/// 按顺序依次尝试多个下载源（GitHub 官方直连 → 多个 GitHub 代理镜像兜底），
/// 某个源全部重试失败后自动切换下一个源，并通过 `tracker` 在界面上告知用户
/// 当前使用的下载源；全部源均失败时返回最后一个源的错误并注明尝试过的源数。
///
/// 断点续传只在单个源内部生效（`download_with_retry` 的字节缓冲按源独立）：
/// 换源必然从头下载，避免把不同来源的半成品拼成一个文件；镜像只是原样透传
/// 官方资产，最终内容仍由 SHA-256 校验兜底。
pub async fn download_file_from_sources<'a, R: Runtime>(
    tracker: &'a ProgressTracker<'a, R>,
    urls: Vec<String>,
) -> Result<Vec<u8>, String> {
    if urls.is_empty() {
        return Err("DOWNLOAD_URL_EMPTY: no download source provided".to_string());
    }
    let mut last_err = String::new();
    for (index, url) in urls.iter().enumerate() {
        // 切换下载源时告知用户（detail 展示在进度面板，log 进入日志流）
        if index > 0 {
            let host = reqwest::Url::parse(url)
                .ok()
                .and_then(|parsed| parsed.host_str().map(|h| h.to_string()))
                .unwrap_or_else(|| url.clone());
            log::warn!(
                "Primary download source failed, switching to fallback source: {}",
                url
            );
            tracker.update(
                0.0,
                format!("Primary source unavailable. Retrying via {host}…"),
                format!("Switch to fallback download source: {url}"),
            );
        }
        match download_with_retry(tracker, url).await {
            Ok(buffer) => return Ok(buffer),
            Err(e) => last_err = e,
        }
    }
    Err(if urls.len() > 1 {
        format!("{last_err}（已尝试 {} 个下载源）", urls.len())
    } else {
        last_err
    })
}

/// 对单个 URL 执行断点续传重试，全部尝试失败返回中文可读错误。
async fn download_with_retry<'a, R: Runtime>(
    tracker: &'a ProgressTracker<'a, R>,
    url: &str,
) -> Result<Vec<u8>, String> {
    let services = &ensure_services(tracker.window.app_handle()).download;
    log::info!("Starting file download: {}", url);
    validate_download_url(url)?;

    // 只在整个下载开始时写一次 "Download <url>" 日志，之后进度由 detail/percentage
    // 驱动：同一 URL 若随每个 50ms 进度 tick 重复写入，日志面板会把同一文件刷成
    // 多条完全相同行（历史 issue：一个文件的下载任务却出现多条日志）。
    tracker.update(0.0, String::new(), format!("Download {}", url));

    // 复用具备 User-Agent 与分段超时的共享客户端
    let client = crate::config::proxy::http_client(
        tracker.window.app_handle(),
        crate::config::proxy::HttpClientConfig {
            user_agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (deepseek-harness-desktop)",
            timeout: None,
            connect_timeout: Some(std::time::Duration::from_secs(20)),
            read_timeout: Some(Duration::from_secs(30)),
        },
    )
    .map_err(|e| {
        log::error!("Failed to create HTTP client: {}", e);
        e
    })?;

    // GitHub CDN（objects/release-assets.githubusercontent.com）的大文件传输
    // 偶发中途断流（连接被重置、chunked body 提前结束，表现为"error decoding
    // response body"），这类瞬时错误重试通常即可成功。重试时带 Range 头从
    // 上次断点续传（CDN 支持 206），避免每次都从头下载 38MB。
    // 最多 MAX_DOWNLOAD_ATTEMPTS 次，失败退避递增（2s/4s/8s/8s）。
    const MAX_DOWNLOAD_ATTEMPTS: usize = 5;
    // buffer 由外层持有：每次尝试在已有字节基础上续传/追加，成功后整体返回
    let mut buffer: Vec<u8> = Vec::new();
    let mut hasher: Option<Sha256> = None;
    for attempt in 1..=MAX_DOWNLOAD_ATTEMPTS {
        if attempt > 1 {
            let delay = Duration::from_secs((1 << (attempt - 1)).min(8));
            log::warn!(
                "Download attempt {}/{} failed, retrying in {}s (resume from {} bytes)",
                attempt - 1,
                MAX_DOWNLOAD_ATTEMPTS,
                delay.as_secs(),
                buffer.len()
            );
            tokio::time::sleep(delay).await;
        }
        match download_attempt(
            &client,
            tracker,
            url,
            attempt,
            MAX_DOWNLOAD_ATTEMPTS,
            &mut buffer,
            &mut hasher,
        )
        .await
        {
            Ok(()) => {
                log::info!("Download completed, {} bytes total", buffer.len());
                if let Some(hasher) = hasher.take() {
                    let digest = format!("{:x}", hasher.finalize());
                    services
                        .download_digests
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .insert(buffer.as_ptr() as usize, digest);
                }
                return Ok(buffer);
            }
            Err(e) => {
                log::warn!(
                    "Download attempt {}/{} failed: {}",
                    attempt,
                    MAX_DOWNLOAD_ATTEMPTS,
                    e
                );
            }
        }
    }
    // 全部尝试失败：只把可读的中文提示暴露给界面（原始传输错误保留在日志，
    // 避免 "error decoding response body" 这类底层信息直接糊在界面上）。
    Err(format!(
        "DOWNLOAD_INTERRUPTED: 下载中断（网络传输被重置），已自动重试 {MAX_DOWNLOAD_ATTEMPTS} 次仍失败，已下载约 {:.1} MB，请检查网络后重试",
        buffer.len() as f64 / 1_000_000.0
    ))
}

/// 下载进度百分比（0.0–100.0）；总长未知（0）时返回 -1 表示「不确定进度」，
/// 避免除零产生 +inf/NaN 污染前端进度条。
fn download_progress_percent(received_total: u64, total_size: u64) -> f64 {
    if total_size > 0 {
        (received_total as f64 / total_size as f64) * 100.0
    } else {
        -1.0
    }
}

/// 单次下载尝试：发起 GET 请求并把响应体流式读入 `buffer`。
///
/// 已有部分数据时自动带 `Range: bytes=<已有>-` 续传；服务端返回 200（不支持
/// Range）则清空从头下载。续传成功不代表整体完成——调用方必须比对摘要校验，
/// 任何中途断流都会以 Err 返回并触发外层重试。
async fn download_attempt<'a, R: Runtime>(
    client: &reqwest::Client,
    tracker: &'a ProgressTracker<'a, R>,
    url: &str,
    attempt: usize,
    max_attempts: usize,
    buffer: &mut Vec<u8>,
    hasher: &mut Option<Sha256>,
) -> Result<(), String> {
    let resume_from = buffer.len() as u64;
    log::debug!(
        "Download attempt {}/{}: {} (resume from {})",
        attempt,
        max_attempts,
        url,
        resume_from
    );

    let mut req = client.get(url);
    if resume_from > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={resume_from}-"));
    }
    let res = req.send().await.map_err(|e| {
        log::error!("Download request failed: {}", e);
        e.to_string()
    })?;
    validate_download_url(res.url().as_str())?;

    // 416 属防御分支：理论上不会发生（断流说明还没收完，resume_from 必然
    // 小于文件总长），若出现则清空 buffer 让下一次尝试从头下载，避免死循环。
    if res.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
        log::warn!("Server returned 416 for range request, restarting from zero");
        buffer.clear();
        *hasher = None;
        return Err(format!("Download failed: HTTP {}", res.status()));
    }
    if !res.status().is_success() {
        log::error!("Download failed with HTTP status: {}", res.status());
        return Err(format!("Download failed: HTTP {}", res.status()));
    }

    // 206 = 续传成功，保留已有字节只追加后续分片；200 = 服务端不支持 Range
    // （或首次下载），整体从头开始。
    let range_accepted = res.status() == reqwest::StatusCode::PARTIAL_CONTENT;
    if !range_accepted && resume_from > 0 {
        log::warn!("Server ignored Range request, restarting download from zero");
        buffer.clear();
        *hasher = None;
    }
    if hasher.is_none() {
        // 首包或断点续传：对已有字节补算后，后续分片只需增量 update。
        let mut state = Sha256::new();
        state.update(buffer.as_slice());
        *hasher = Some(state);
    }

    // 进度按"已收字节 + 本次分片"计算；总长 = 断点偏移 + 本次 Content-Length
    let total_size = if range_accepted {
        resume_from + res.content_length().unwrap_or(0)
    } else {
        res.content_length().unwrap_or(0)
    };
    log::debug!("File size: {} bytes", total_size);
    let mut stream = res.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| {
            log::error!("Download stream read error: {}", e);
            e.to_string()
        })?;
        buffer.extend_from_slice(&chunk);
        if let Some(state) = hasher.as_mut() {
            state.update(&chunk);
        }
        let received_total = buffer.len() as u64;
        // 未知总长（服务器未给 Content-Length/分块传输）时进度取 -1，
        // 避免 `received / 0 = +inf` 或 NaN 进度传给前端
        let progress_pct = download_progress_percent(received_total, total_size);
        tracker.update(
            progress_pct,
            format!(
                "Downloaded {:.1} MB / {:.1} MB",
                received_total as f64 / 1_000_000.0,
                total_size as f64 / 1_000_000.0
            ),
            // 进度阶段不再重复写 URL：仅由上面的 "Download <url>" 一行标识本次
            // 下载，避免随进度 tick 产生大量重复日志（前端对空 log 直接忽略）。
            String::new(),
        );
    }

    log::info!(
        "Download attempt {}/{} succeeded, {} bytes in buffer",
        attempt,
        max_attempts,
        buffer.len()
    );
    Ok(())
}

fn validate_download_url(url: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("DOWNLOAD_URL_INVALID: {e}"))?;
    let trusted_host = matches!(
        parsed.host_str(),
        Some(
            "registry.npmjs.org"
                | "github.com"
                | "release-assets.githubusercontent.com"
                | "objects.githubusercontent.com"
                // 国内镜像：npm registry 镜像与 GitHub Release 代理
                // （原样透传，重定向后仍落在镜像自身域名）
                | "npmmirror.com"
                | "cdn.npmmirror.com"
                | "registry.npmmirror.com"
                | "gh-proxy.com"
                | "gh.llkk.cc"
                | "ghfast.top"
                | "ghproxy.net"
        )
    );
    if parsed.scheme() != "https" || !trusted_host {
        return Err(format!("DOWNLOAD_SOURCE_UNTRUSTED: {url}"));
    }
    Ok(())
}

/// 校验下载内容的 SHA-256，拒绝未通过完整性校验的运行时与核心包。
pub fn verify_sha256(
    services: &DownloadServices,
    buffer: &[u8],
    expected: &str,
) -> Result<(), String> {
    let expected = expected
        .strip_prefix("sha256:")
        .unwrap_or(expected)
        .trim()
        .to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("INTEGRITY_METADATA_INVALID: expected SHA-256 is invalid".to_string());
    }
    let streamed = services
        .download_digests
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(&(buffer.as_ptr() as usize));
    let actual = streamed.unwrap_or_else(|| format!("{:x}", Sha256::digest(buffer)));
    if actual != expected {
        return Err(format!(
            "INTEGRITY_CHECK_FAILED: SHA-256 mismatch, expected {expected}, got {actual}"
        ));
    }
    Ok(())
}

