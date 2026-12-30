//! GitHub Release 元数据拉取（走 HTML/atom 页面，绕开未认证 API 限流）。
//!
//! 不依赖 api.github.com，仅通过 `releases.atom` 与 `releases/expanded_assets/<tag>`
//! 轻量解析最新 tag、发布时间、资产名与作者填写的 SHA-256 摘要。摘要缺失不阻断
//! 官方直连下载，但会禁用镜像兜底（见 [`super::install`]）。
//!
//! 更新只接受 `v` 或 `webview2-v` 前缀的纯正式 semver；GitHub 的 prerelease 标记不参与判定。
//! rc/beta/alpha 等 pre-release 与手动测试 release（`test-*` tag）一律跳过。
//! 旧预览渠道的 `webview2-v` 与当前正式发布的 `v` 前缀并存时按同一版本比较。
//!
//! 夜间构建（`nightly-YYYYMMDD` 的滚动 pre-release）同样被跳过，但 `releases.atom`
//! 只保留最近 10 条且 CDN 可能滞后于已删除的旧 tag：窗口里一条正式版都看不见时会问
//! `/releases/latest`；候选资产页 404/410 视为该 tag 已撤回并继续看下一个候选；仍找不到时
//! 再翻 `releases` 列表页（HTML，支持 `?page=`）继续找本渠道的正式版。

use std::time::Duration;

use super::REPO_URL;
use super::version::{current_version, is_newer, is_stable, parse_version, pick_asset};

/// 最新可用发布信息（仅在有更新且匹配到当前平台安装包时才有意义）
#[derive(Debug, Clone)]
pub(super) struct LatestRelease {
    pub(super) version: String,
    pub(super) tag: String,
    pub(super) published_at: String,
    pub(super) url: String,
    pub(super) asset_name: String,
    /// release 资产页（expanded_assets）中作者填写的 SHA-256 摘要
    /// （`sha256:<64hex>`）。`None` 表示无法取得可信摘要——此时镜像源
    /// 不可用作下载（无完整性凭据），仅官方直连可按旧行为继续。
    pub(super) digest: Option<String>,
}

/// 构造带统一 UA 的 HTTP 客户端（并发小、超时短）。
fn http_client(app_handle: &crate::AppHandle) -> Result<reqwest::Client, String> {
    crate::config::proxy::http_client(
        app_handle,
        crate::config::proxy::HttpClientConfig {
            user_agent: "deepseek-harness-desktop",
            timeout: Some(Duration::from_secs(5)),
            connect_timeout: None,
            read_timeout: None,
        },
    )
    .map_err(|e| format!("UPDATE_CLIENT: {e}"))
}

/// 定位 `marker` 之后到 `end_marker` 之间的内容（用于轻量解析 atom/HTML）。
fn find_token<'a>(s: &'a str, marker: &str, end_marker: &str) -> Option<&'a str> {
    let start = s.find(marker)? + marker.len();
    let end = s[start..].find(end_marker).map(|e| start + e)?;
    Some(&s[start..end])
}

/// 从 releases.atom 正文解析全部 (tag, 发布时间)，按 feed 顺序（最新在前）。
///
/// GitHub 的 atom feed 会包含 pre-release（rc/beta/alpha）与手动测试 release
/// （`prerelease: true`），是否参与更新判定由调用方按 [`super::version::is_stable`]
/// 过滤。纯函数，便于测试。
fn parse_atom_entries(body: &str) -> Vec<(String, String)> {
    let mut releases = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find("<entry>") {
        let end = rest[start..]
            .find("</entry>")
            .map(|e| start + e)
            .unwrap_or(rest.len());
        let block = &rest[start..end];
        if let Some(tag) = find_token(block, "releases/tag/", "\"") {
            let published_at = find_token(block, "<updated>", "</updated>")
                .unwrap_or_default()
                .to_string();
            releases.push((tag.to_string(), published_at));
        }
        rest = &rest[end..];
    }
    releases
}

/// 拉取 releases.atom 并解析全部 release（不走 api.github.com，不受未认证限流约束）。
async fn fetch_releases_meta(
    client: &reqwest::Client,
    repo: &str,
) -> Result<Vec<(String, String)>, String> {
    let body = client
        .get(format!("{repo}/releases.atom"))
        .send()
        .await
        .map_err(|e| format!("UPDATE_ATOM: {e}"))?
        .error_for_status()
        .map_err(|e| format!("UPDATE_ATOM: {e}"))?
        .text()
        .await
        .map_err(|e| format!("UPDATE_ATOM: {e}"))?;
    let releases = parse_atom_entries(&body);
    if !body.trim_end().ends_with("</feed>") || releases.is_empty() {
        return Err("UPDATE_PARSE: no releases found in atom feed".to_string());
    }
    Ok(releases)
}

/// 从 expanded_assets 页面 HTML 中提取给定 tag 的全部资产文件名（纯函数，便于测试）。
fn extract_asset_names(html: &str, tag: &str) -> Vec<String> {
    let needle = format!("releases/download/{tag}/");
    let mut names = Vec::new();
    let mut start = 0;
    while let Some(pos) = html[start..].find(&needle) {
        let after = start + pos + needle.len();
        let end = html[after..]
            .find('"')
            .map(|e| after + e)
            .unwrap_or(html.len());
        names.push(html[after..end].to_string());
        start = end;
    }
    names
}

fn parse_digest_from_expanded_assets(body: &str, tag: &str, expected_name: &str) -> Option<String> {
    let link = format!("releases/download/{tag}/{expected_name}\"");
    let (_, tail) = body.split_once(&link)?;
    let (row, _) = tail.split_once("</li>")?;
    let row = row.split("<li").next()?;
    let (_, hash) = row.split_once("sha256:")?;
    let hex = hash.split(|c: char| !c.is_ascii_hexdigit()).next()?;
    (hex.len() == 64).then(|| format!("sha256:{hex}"))
}

/// 一次性拉取 expanded_assets 页面，同时提取资产名列表与该页面的原始 HTML。
///
/// 返回页面正文供调用方按**选中的资产名**精确解析其摘要——多平台 release 的
/// expanded_assets 会列出所有平台的安装包，各带一个 `sha256:`，不能取「页面里
/// 第一个能解析出摘要的资产」，否则会把别的资产的摘要套到当前平台安装包上，
/// 导致完整性校验必然失败（见 `fetch_latest_release`）。
async fn fetch_expanded_assets(
    client: &reqwest::Client,
    repo: &str,
    tag: &str,
) -> Result<(Vec<String>, String), String> {
    let response = client
        .get(format!("{repo}/releases/expanded_assets/{tag}"))
        .send()
        .await
        .map_err(|e| format!("UPDATE_ASSETS: {e}"))?;
    if matches!(
        response.status(),
        reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::GONE
    ) {
        log::warn!(
            "UPDATE_SKIP: {tag} 的发布资产页已不存在（HTTP {}）",
            response.status()
        );
        return Ok((Vec::new(), String::new()));
    }
    let body = response
        .error_for_status()
        .map_err(|e| format!("UPDATE_ASSETS: {e}"))?
        .text()
        .await
        .map_err(|e| format!("UPDATE_ASSETS: {e}"))?;
    let names = extract_asset_names(&body, tag);
    Ok((names, body))
}

/// 从 atom feed 筛出本渠道的更高正式版本，按 semver 降序排列。
///
/// 同时回报窗口里是否出现过正式版：`releases.atom` 只保留最近 10 条，夜间版把窗口
/// 占满后该值为 false，调用方必须改用 `/releases/latest` 兜底。纯函数，便于测试。
fn stable_candidates(
    releases: &[(String, String)],
    current: &str,
) -> (Vec<(String, String)>, bool) {
    let mut candidates = Vec::new();
    let mut saw_stable = false;
    for (tag, published_at) in releases {
        let Some(version) = stable_tag_version(tag) else {
            log::debug!("UPDATE_SKIP: {tag} 非法 semver（手动测试 release?），跳过");
            continue;
        };
        saw_stable = true;
        if !is_newer(version, current) {
            log::debug!("UPDATE_SKIP: {tag} 不高于当前版本 {current}");
            continue;
        }
        candidates.push((tag.clone(), published_at.clone()));
    }
    candidates.sort_by_cached_key(|(tag, _)| {
        std::cmp::Reverse(parse_version(stable_tag_version(tag).unwrap()))
    });
    (candidates, saw_stable)
}

fn stable_tag_version(tag: &str) -> Option<&str> {
    let version = tag
        .strip_prefix("webview2-v")
        .or_else(|| tag.strip_prefix('v'))?;
    semver::Version::parse(version)
        .ok()
        .filter(is_stable)
        .map(|_| version)
}

#[cfg(test)]
fn is_stable_tag(tag: &str) -> bool {
    stable_tag_version(tag).is_some()
}

/// 从 `/releases/latest` 302 之后的最终 URL 解析 tag（纯函数，便于测试）。
///
/// 该端点由 GitHub 保证排除 pre-release 与草稿，解析结果必然是正式版 tag；tag 自带
/// `/` 的极端情况会被截断，本仓正式版 tag 形如 `v0.22.3`，不受影响。
fn parse_latest_tag(url: &str) -> Option<String> {
    const MARKER: &str = "/releases/tag/";
    let rest = &url[url.find(MARKER)? + MARKER.len()..];
    let end = rest.find(['?', '#', '/']).unwrap_or(rest.len());
    let tag = &rest[..end];
    (!tag.is_empty()).then(|| tag.to_string())
}

/// 从 releases 列表页（HTML，支持 `?page=N`）解析出现的 tag，按页面顺序去重。
///
/// `releases.atom` 只有最近 10 条且**不接受 `?page=`**（实测第 2 页与第 1 页内容相同），
/// 夜间版滚满窗口后 atom 里再也看不到正式版，而 `/releases/latest` 只能给一个 tag：
/// 当它没有当前平台安装包时，只有这个可翻页的 HTML 列表能继续往更旧的正式版找。
fn parse_release_listing_tags(html: &str) -> Vec<String> {
    const MARKER: &str = "/releases/tag/";
    let mut tags: Vec<String> = Vec::new();
    let mut from = 0;
    while let Some(offset) = html[from..].find(MARKER) {
        let start = from + offset + MARKER.len();
        let tail = &html[start..];
        // 形如 `…/releases/tag/v0.22.3"`（相对链接）或 `…/releases/tag/v0.22.3?expanded=true`
        let end = tail.find(['"', '\'', '?', '#', '>']).unwrap_or(tail.len());
        let tag = &tail[..end];
        if !tag.is_empty() && !tags.iter().any(|t| t == tag) {
            tags.push(tag.to_string());
        }
        // 必须前进：`end == 0` 时退回到 tag 起点，也至少比上一轮的 from 前进了一个 MARKER
        from = start + end;
    }
    tags
}

/// 从列表页解析出的 tag 里筛出可用的更旧正式版候选（最新在前），剔除已试过的 tag。
///
/// 与 [`stable_candidates`] 同一套过滤规则（非法 semver / pre-release / 不高于当前版本的
/// 全部跳过）；差别是列表页只有相对时间，不值得为发布时间再多请求一次，故透传空串。
fn listed_stable_candidates(
    tags: &[String],
    current: &str,
    skip: &[String],
) -> Vec<(String, String)> {
    let releases = tags
        .iter()
        .filter(|tag| !skip.iter().any(|s| tag == &s))
        .map(|tag| (tag.clone(), String::new()))
        .collect::<Vec<_>>();
    stable_candidates(&releases, current).0
}

/// 形如 `2026-10-06T16:11:01Z` 的 ISO-8601 UTC 时间戳。
fn is_iso_utc(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 20
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && bytes[16] == b':'
        && value.ends_with('Z')
        && value[..19]
            .bytes()
            .enumerate()
            .all(|(i, b)| matches!(i, 4 | 7 | 10 | 13 | 16) || b.is_ascii_digit())
}

/// 从 release 页面 HTML 解析发布时间：页面里第一个 ISO-8601 的 `datetime="…"`。
///
/// GitHub 在同一页里还会渲染提交时间等其它 `datetime`，其中展示用的那种形如
/// `2026-10-06 15:28:28 UTC`（不是 ISO），必须跳过，否则「发布日期」会取到提交时间。
fn parse_published_at(html: &str) -> Option<String> {
    const MARKER: &str = "datetime=\"";
    let mut rest = html;
    while let Some(pos) = rest.find(MARKER) {
        let tail = &rest[pos + MARKER.len()..];
        let end = tail.find('"')?;
        let value = &tail[..end];
        if is_iso_utc(value) {
            return Some(value.to_string());
        }
        rest = &tail[end..];
    }
    None
}

/// 查询 `/releases/latest`，返回最新正式版 tag（GitHub 侧已排除 pre-release 与草稿）。
///
/// 仓库一个正式版都没有时该端点直接 404：这是「无更新」而不是检查失败，必须返回
/// `Ok(None)`，否则界面会把「已是最新」显示成检查出错。
async fn fetch_latest_stable_tag(
    client: &reqwest::Client,
    repo: &str,
) -> Result<Option<String>, String> {
    let response = client
        .get(format!("{repo}/releases/latest"))
        .send()
        .await
        .map_err(|e| format!("UPDATE_LATEST: {e}"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let response = response
        .error_for_status()
        .map_err(|e| format!("UPDATE_LATEST: {e}"))?;
    Ok(parse_latest_tag(response.url().as_str()))
}

/// 翻 `releases` 列表页（HTML，支持 `?page=`）找比兜底候选更旧的可用正式版。
///
/// 一页只有 10 条且夜间版会占满前几页，因此逐页翻到出现候选为止（最多 `LISTING_PAGES`
/// 页）——第一页就可能拿到多个更旧的正式版，多了没有意义。返回空表示确实没有更旧的
/// 正式版（此时「没有可用更新」是正确结论，不是检查失败）。
async fn fetch_listed_stable_candidates(
    client: &reqwest::Client,
    repo: &str,
    current: &str,
    skip: &[String],
) -> Result<Vec<(String, String)>, String> {
    const LISTING_PAGES: u32 = 3;
    let mut found: Vec<(String, String)> = Vec::new();
    for page in 1..=LISTING_PAGES {
        let body = client
            .get(format!("{repo}/releases?page={page}"))
            .send()
            .await
            .map_err(|e| format!("UPDATE_LISTING: {e}"))?
            .error_for_status()
            .map_err(|e| format!("UPDATE_LISTING: {e}"))?
            .text()
            .await
            .map_err(|e| format!("UPDATE_LISTING: {e}"))?;
        let tags = parse_release_listing_tags(&body);
        if tags.is_empty() {
            // 页面结构变化或已到末页：再翻下去只会重复拿到空列表
            break;
        }
        found.extend(listed_stable_candidates(&tags, current, skip));
        if !found.is_empty() {
            break;
        }
    }
    Ok(found)
}

/// 拉取某个 release 的 tag 页面并解析发布时间（解析不出来返回 `None`，不阻断更新检查）。
pub(super) async fn fetch_tag_published_at(
    app_handle: &crate::AppHandle,
    tag: &str,
) -> Result<Option<String>, String> {
    let body = http_client(app_handle)?
        .get(format!("{REPO_URL}/releases/tag/{tag}"))
        .send()
        .await
        .map_err(|e| format!("UPDATE_TAG: {e}"))?
        .error_for_status()
        .map_err(|e| format!("UPDATE_TAG: {e}"))?
        .text()
        .await
        .map_err(|e| format!("UPDATE_TAG: {e}"))?;
    Ok(parse_published_at(&body))
}

/// 按顺序（最新在前）返回首个在当前平台有匹配安装包的正式版。
///
/// 没有匹配安装包时继续看下一个候选（见 [`fetch_latest_release`] 的语义说明）。
async fn first_matching_release(
    client: &reqwest::Client,
    repo: &str,
    candidates: Vec<(String, String)>,
) -> Result<Option<LatestRelease>, String> {
    for (tag, published_at) in candidates {
        let Some(version) = stable_tag_version(&tag) else {
            continue;
        };
        if let Some(release) =
            fetch_release_assets(client, repo, &tag, version, &published_at).await?
        {
            return Ok(Some(release));
        }
    }
    Ok(None)
}

/// 查询最新可用的**正式版** Release（无缓存，每次实时检查，走 HTML/atom 而非
/// api.github.com）。
///
/// 返回 `Ok(Some(LatestRelease))` 表示有更新且匹配到当前平台安装包；
/// `Ok(None)` 表示无更新（或未匹配到资产）。网络失败返回 Err。
pub(super) async fn fetch_latest_release(
    app_handle: &crate::AppHandle,
) -> Result<Option<LatestRelease>, String> {
    if !super::version::supports_stable_updates(&app_handle.config().identifier) {
        return Ok(None);
    }
    let client = http_client(app_handle)?;
    let current = current_version();
    match fetch_latest_release_from(&client, REPO_URL, &current).await {
        Ok(result) => Ok(result),
        Err(error) => {
            // 官方直连整体失败才走用户配置的代理站：代理站同时提供版本与摘要，
            // 属于用户显式信任的来源。
            let mut last_error = error;
            for base in super::mirror_bases(app_handle) {
                let repo = format!("{base}{REPO_URL}");
                match fetch_latest_release_from(&client, &repo, &current).await {
                    Ok(result) => return Ok(result),
                    Err(error) => last_error = error,
                }
            }
            Err(last_error)
        }
    }
}

async fn fetch_latest_release_from(
    client: &reqwest::Client,
    repo: &str,
    current: &str,
) -> Result<Option<LatestRelease>, String> {
    match fetch_releases_meta(client, repo).await {
        Ok(releases) => {
            let (candidates, saw_stable) = stable_candidates(&releases, current);
            if saw_stable {
                return first_matching_release(client, repo, candidates).await;
            }
        }
        Err(error) => {
            log::warn!("Desktop update feed unavailable, trying latest stable release: {error}")
        }
    }
    let mut fallback: Vec<(String, String)> = Vec::new();
    if let Some(tag) = fetch_latest_stable_tag(client, repo).await? {
        if stable_tag_version(&tag).is_some_and(|version| is_newer(version, current)) {
            // 发布时间只有 feed 正文才有：兜底路径不为它再多请求一次页面。该字段仅随
            // 更新信息透传给前端、界面不展示（关于对话框的发布日期走 `about.rs`）。
            fallback.push((tag, String::new()));
        } else {
            log::debug!("UPDATE_SKIP: {tag} 非可用正式版（非法/预发布/不高于 {current}）");
        }
    }
    let skip: Vec<String> = fallback.iter().map(|(tag, _)| tag.clone()).collect();
    if let Some(release) = first_matching_release(client, repo, fallback).await? {
        return Ok(Some(release));
    }

    let older = fetch_listed_stable_candidates(client, repo, current, &skip).await?;
    first_matching_release(client, repo, older).await
}

/// 为选定的正式版 tag 挑选当前平台安装包并解析摘要。
///
/// 摘要必须按**当前平台选中的资产**解析：多平台 release 的页面里每个安装包
/// 各有各的 `sha256:`，取错资产（如页面里第一个）会拿别的包的摘要来校验，
/// 导致 `INTEGRITY_CHECK_FAILED` 误伤合法下载。摘要缺失不阻断官方直连下载，
/// 但镜像兜底需要可信摘要（见 [`super::install`]）防止投毒。
///
/// 返回 `None` 表示该 release 无匹配当前平台的安装包（调用方继续看更旧的正式版）。
async fn fetch_release_assets(
    client: &reqwest::Client,
    repo: &str,
    tag: &str,
    version: &str,
    published_at: &str,
) -> Result<Option<LatestRelease>, String> {
    // 一次拉取 expanded_assets 页面，得到资产名列表与原始 HTML（避免两次请求）
    let (names, body) = fetch_expanded_assets(client, repo, tag).await?;
    let Some(asset_name) = pick_asset(&names) else {
        log::debug!("UPDATE_SKIP: {tag} 无当前平台安装包，继续看更旧的正式版");
        return Ok(None);
    };

    let digest = parse_digest_from_expanded_assets(&body, tag, &asset_name);
    log::debug!(
        "Release {tag} digest for picked asset {}: {}",
        asset_name,
        digest.as_deref().map(|d| &d[..12]).unwrap_or("<none>")
    );

    // 下载地址由 tag + 资产名直接构造，无需 API
    let url = format!("{repo}/releases/download/{tag}/{asset_name}");
    Ok(Some(LatestRelease {
        version: version.to_string(),
        tag: tag.to_string(),
        published_at: published_at.to_string(),
        url,
        asset_name,
        digest,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_accept_canonical_and_legacy_stable_tags_in_descending_order() {
        let releases = [
            "v99.0.0",
            "99.0.0",
            "electron-v99.0.0",
            "webview2-v99.0.0-rc.1",
            "webview2-v99.0.0+nightly",
            "nightly-20261120",
            "webview2-v0.32.0",
            "v0.35.12",
            "webview2-v0.33.0",
            "webview2-v0.31.0",
        ]
        .map(|tag| (tag.to_string(), String::new()));
        let expected = vec![
            ("v99.0.0".to_string(), String::new()),
            ("v0.35.12".to_string(), String::new()),
            ("webview2-v0.33.0".to_string(), String::new()),
            ("webview2-v0.32.0".to_string(), String::new()),
        ];
        assert_eq!(
            stable_candidates(&releases, "0.31.22"),
            (expected.clone(), true)
        );
        let tags = releases
            .iter()
            .map(|(tag, _)| tag.clone())
            .collect::<Vec<_>>();
        assert_eq!(listed_stable_candidates(&tags, "0.31.22", &[]), expected);
        assert_eq!(
            stable_candidates(&releases[1..6], "0.31.22"),
            (vec![], false)
        );
        assert_eq!(stable_tag_version("v0.35.12"), Some("0.35.12"));
        assert_eq!(stable_tag_version("webview2-v0.35.12"), Some("0.35.12"));
        assert_eq!(stable_tag_version("v0.36.0-beta.1"), None);
        assert_eq!(stable_tag_version("electron-v0.35.12"), None);
    }

    #[cfg(target_os = "windows")]
    async fn webview2_fixture(
        feed: &str,
        listing: Option<&str>,
        msi_only: bool,
        wrong_latest: bool,
    ) -> LatestRelease {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        tokio::time::timeout(Duration::from_secs(5), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let repo = format!("http://{}/ACGNnsj/deepseek-harness-desktop-webview2", listener.local_addr().unwrap());
            let prefix = "/ACGNnsj/deepseek-harness-desktop-webview2";
            let mut routes = vec![(format!("{prefix}/releases.atom"), "200 OK", feed.to_string())];
            if let Some(listing) = listing {
                if wrong_latest {
                    routes.push((format!("{prefix}/releases/latest"), "302 Found\r\nLocation: /releases/tag/electron-v99.0.0", String::new()));
                    routes.push(("/releases/tag/electron-v99.0.0".into(), "200 OK", String::new()));
                } else {
                    routes.push((format!("{prefix}/releases/latest"), "404 Not Found", String::new()));
                }
                routes.push((format!("{prefix}/releases?page=1"), "200 OK", listing.to_string()));
            }
            let mut assets = vec![("Deepseek.Harness.Desktop_0.32.0_x64_en-US.msi", "416bbb0a7865e36bc7d3faa234f1d24485a58e3837e9f36fe16f23c68ba7d99d")];
            if !msi_only { assets.push(("Deepseek.Harness.Desktop_0.32.0_x64-setup.exe", "6dc45eb848d6d8deeffd2ba8ff9f457ee50f4aeea6cf89054243bf4527abec40")); }
            let body = assets.iter().map(|(name, hash)| format!(r#"<li><a href="{prefix}/releases/download/webview2-v0.32.0/{name}">{name}</a><span>sha256:{hash}</span></li>"#)).collect::<String>();
            routes.push((format!("{prefix}/releases/expanded_assets/webview2-v0.32.0"), "200 OK", body));
            let server = tokio::spawn(async move {
                for (path, status, body) in routes {
                    let (socket, _) = listener.accept().await.unwrap();
                    let mut socket = BufReader::new(socket);
                    let mut line = String::new();
                    socket.read_line(&mut line).await.unwrap();
                    assert!(line.starts_with(&format!("GET {path} ")), "{line}");
                    loop { line.clear(); assert_ne!(socket.read_line(&mut line).await.unwrap(), 0); if line == "\r\n" { break; } }
                    socket.get_mut().write_all(format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
                }
            });
            let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(2)).build().unwrap();
            let result = fetch_latest_release_from(&client, &repo, "0.31.22").await;
            if !matches!(&result, Ok(Some(_))) { server.abort(); panic!("expected WebView2 release, got {result:?}"); }
            server.await.unwrap();
            let release = result.unwrap().unwrap();
            let name = if msi_only { "Deepseek.Harness.Desktop_0.32.0_x64_en-US.msi" } else { "Deepseek.Harness.Desktop_0.32.0_x64-setup.exe" };
            assert_eq!(release.version, "0.32.0");
            assert_eq!(release.tag, "webview2-v0.32.0");
            assert_eq!(release.asset_name, name);
            assert_eq!(release.url, format!("{repo}/releases/download/webview2-v0.32.0/{name}"));
            assert_eq!(release.digest.as_deref(), Some(if msi_only { "sha256:416bbb0a7865e36bc7d3faa234f1d24485a58e3837e9f36fe16f23c68ba7d99d" } else { "sha256:6dc45eb848d6d8deeffd2ba8ff9f457ee50f4aeea6cf89054243bf4527abec40" }));
            release
        }).await.unwrap()
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn webview2_atom_prerelease_flag_still_selects_nsis() {
        webview2_fixture(r#"<feed><entry><link href="/releases/tag/webview2-v99.0.0-rc.1"/></entry><entry><link href="/releases/tag/webview2-v0.32.0"/><category term="prerelease"/></entry></feed>"#, None, false, false).await;
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn webview2_listing_after_latest_404_selects_msi_fallback() {
        webview2_fixture(r#"<feed><entry><link href="/releases/tag/nightly-20261120"/></entry></feed>"#, Some(r#"<a href="/releases/tag/electron-v99.0.0">other channel</a><a href="/releases/tag/webview2-v0.32.0">Pre-release</a>"#), true, false).await;
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn webview2_listing_after_wrong_channel_latest_selects_nsis() {
        webview2_fixture(
            r#"<feed><entry><link href="/releases/tag/electron-v99.0.0"/></entry></feed>"#,
            Some(r#"<a href="/releases/tag/webview2-v0.32.0">Pre-release</a>"#),
            false,
            true,
        )
        .await;
    }

    #[test]
    fn find_token_extracts_between_markers() {
        let s =
            r#"<link rel="alternate" href="https://github.com/x/releases/tag/webview2-v0.6.6"/>"#;
        assert_eq!(
            find_token(s, "releases/tag/", "\""),
            Some("webview2-v0.6.6")
        );
        let s2 = "<updated>2026-08-19T09:27:38Z</updated>";
        assert_eq!(
            find_token(s2, "<updated>", "</updated>"),
            Some("2026-08-19T09:27:38Z")
        );
        assert_eq!(find_token("no marker", "releases/tag/", "\""), None);
    }

    /// feed 解析回归：多 entry 按序解析；pre-release 与手动测试 tag 照常解析
    /// （是否参与更新判定由调用方按 `is_stable` 过滤）。
    #[test]
    fn parse_atom_entries_multiple_entries_in_order() {
        let feed = r#"<feed>
            <entry><id>1</id><link rel="alternate" href="/hairyf/deepseek-harness-desktop/releases/tag/webview2-v0.7.14-rc.1"/><updated>2026-08-20T01:00:00Z</updated></entry>
            <entry><id>2</id><link rel="alternate" href="/hairyf/deepseek-harness-desktop/releases/tag/webview2-v0.7.13"/><updated>2026-08-19T00:00:00Z</updated></entry>
            <entry><id>3</id><link rel="alternate" href="/hairyf/deepseek-harness-desktop/releases/tag/test-main-42"/></entry>
        </feed>"#;
        assert_eq!(
            parse_atom_entries(feed),
            vec![
                (
                    "webview2-v0.7.14-rc.1".to_string(),
                    "2026-08-20T01:00:00Z".to_string()
                ),
                (
                    "webview2-v0.7.13".to_string(),
                    "2026-08-19T00:00:00Z".to_string()
                ),
                ("test-main-42".to_string(), String::new()),
            ]
        );
        assert!(parse_atom_entries("").is_empty());
        assert!(parse_atom_entries("<feed></feed>").is_empty());
    }

    #[test]
    fn extract_asset_names_parses_download_links() {
        let tag = "webview2-v0.6.6";
        let html = r#"
            <a href="/hairyf/deepseek-harness-desktop/releases/download/webview2-v0.6.6/x64-setup.exe">x</a>
            <a href="/hairyf/deepseek-harness-desktop/releases/download/webview2-v0.6.6/x64_en-US.msi">y</a>
            <a href="/hairyf/deepseek-harness-desktop/releases/download/webview2-v0.6.5/old.dmg">z</a>
        "#;
        let names = extract_asset_names(html, tag);
        assert_eq!(names, vec!["x64-setup.exe", "x64_en-US.msi"]);
        assert!(extract_asset_names(html, "webview2-v9.9.9").is_empty());
        assert!(extract_asset_names("", tag).is_empty());
    }

    #[tokio::test]
    async fn atom_failure_uses_latest_stable_release_and_matches_platform_asset() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let repo = format!("http://{}", listener.local_addr().unwrap());
        let asset = pick_asset(
            &["app.AppImage", "app.deb", "app.rpm", "app.dmg", "app.exe"].map(str::to_string),
        )
        .unwrap();
        let expected = format!("sha256:{}", "a".repeat(64));
        let body = format!(
            r#"<li><a href="/releases/download/webview2-v99.0.0/{asset}">{asset}</a><span>{expected}</span></li>"#
        );
        let server = tokio::spawn(async move {
            for (path, status, headers, body) in [
                ("/releases.atom", "503 Service Unavailable", "", ""),
                (
                    "/releases/latest",
                    "302 Found",
                    "Location: /releases/tag/webview2-v99.0.0\r\n",
                    "",
                ),
                ("/releases/tag/webview2-v99.0.0", "200 OK", "", ""),
                (
                    "/releases/expanded_assets/webview2-v99.0.0",
                    "200 OK",
                    "",
                    body.as_str(),
                ),
            ] {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut line = String::new();
                socket.read_line(&mut line).await.unwrap();
                assert!(line.starts_with(&format!("GET {path} ")), "{line}");
                loop {
                    line.clear();
                    assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                socket.get_mut().write_all(format!(
                    "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ).as_bytes()).await.unwrap();
            }
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let release = fetch_latest_release_from(&client, &repo, "98.0.0")
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(release.tag, "webview2-v99.0.0");
        assert_eq!(release.asset_name, asset);
        assert_eq!(release.digest, Some(expected));
    }

    #[test]
    fn missing_asset_digest_does_not_borrow_from_another_row() {
        let other = "b".repeat(64);
        let html = format!(
            r#"<li><a href="/x/y/releases/download/webview2-v0.7.5/app.deb">app.deb</a></li>
                <li><a href="/x/y/releases/download/webview2-v0.7.5/app.deb.exe">app.deb.exe</a>
                <span>sha256:{other}</span></li>"#
        );
        assert_eq!(
            parse_digest_from_expanded_assets(&html, "webview2-v0.7.5", "app.deb"),
            None
        );
        assert_eq!(
            parse_digest_from_expanded_assets(&html, "webview2-v0.7.5", "app.deb.exe"),
            Some(format!("sha256:{other}"))
        );
    }

    /// 摘要解析回归：识别 `sha256:<64hex>`（含中文/多字节前缀），拒绝非法摘要。
    #[test]
    fn parse_digest_from_expanded_assets_extracts_sha256() {
        let hex = format!("sha256:{}", "a".repeat(64));
        let html = format!(
            r#"<li><a href="/x/y/releases/download/webview2-v0.7.5/app.dmg">设置包</a><span>{hex}</span></li>"#
        );
        let digest = parse_digest_from_expanded_assets(&html, "webview2-v0.7.5", "app.dmg");
        let expected = format!("sha256:{}", "a".repeat(64));
        assert_eq!(digest.as_deref(), Some(expected.as_str()));

        // 无匹配资产 → None
        assert!(
            parse_digest_from_expanded_assets(&html, "webview2-v0.7.5", "app-x86_64.dmg").is_none()
        );
        // 摘要长度/字符不合法 → None
        let bad = r#"<li><a href="/x/y/releases/download/webview2-v0.7.5/app.dmg">app.dmg</a>sha256:zz</li>"#;
        assert!(parse_digest_from_expanded_assets(bad, "webview2-v0.7.5", "app.dmg").is_none());
    }

    /// 回归：多平台 release 页面里每个资产各带一个 `sha256:`，摘要必须按**所选
    /// 资产**解析，绝不能拿页面里第一个资产的摘要 —— 否则校验会把别的安装包的
    /// 摘要套到当前平台包上（INTEGRITY_CHECK_FAILED）。
    #[test]
    fn digest_is_resolved_per_picked_asset_not_first_in_page() {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        // 模拟真实 expanded_assets：每个资产行 = 下载链接 + 紧跟其后的 sha256，
        // 页面顺序为 rpm（第一个）→ setup.exe（第二个），两者摘要不同。
        let body = format!(
            r#"<li><a href="/x/y/releases/download/webview2-v0.7.5/app.rpm">app.rpm</a><span>sha256:{a}</span></li>
               <li><a href="/x/y/releases/download/webview2-v0.7.5/setup.exe">setup.exe</a><span>sha256:{b}</span></li>"#
        );
        // 旧实现「取页面里第一个能解析的资产」会拿到 rpm 的摘要（a），
        // 而实际选中的是 setup.exe —— 修复后必须返回 setup.exe 自己的摘要（b）。
        let rpm_digest = parse_digest_from_expanded_assets(&body, "webview2-v0.7.5", "app.rpm");
        let picked_digest =
            parse_digest_from_expanded_assets(&body, "webview2-v0.7.5", "setup.exe");
        let expected_rpm = format!("sha256:{a}");
        let expected_picked = format!("sha256:{b}");
        assert_eq!(rpm_digest.as_deref(), Some(expected_rpm.as_str()));
        assert_eq!(picked_digest.as_deref(), Some(expected_picked.as_str()));
        // 两个摘要必须不同才是「多资产 + 各自摘要」的有效回归用例
        assert_ne!(rpm_digest, picked_digest);
    }

    /// 回归：夜间版/滚动别名占满 feed 窗口时必须产出空候选，且 `saw_stable` 为 false
    /// —— 否则调用方不会走 `/releases/latest` 兜底，正式版用户的更新检查会静默失效
    /// （用户永远停在当前版本）。
    #[test]
    fn stable_candidates_reports_window_without_stable() {
        let nightlies: Vec<(String, String)> = (1..=10)
            .map(|day| {
                (
                    format!("nightly-202610{day:02}"),
                    format!("2026-10-{day:02}T18:00:00Z"),
                )
            })
            .collect();
        let (candidates, saw_stable) = stable_candidates(&nightlies, "0.22.3");
        assert!(candidates.is_empty());
        assert!(!saw_stable);

        // 滚动别名 tag（无日期）同样不参与判定，不得被误当成版本
        let mut mixed = nightlies.clone();
        mixed.insert(
            0,
            ("nightly".to_string(), "2026-10-11T18:00:00Z".to_string()),
        );
        let (candidates, saw_stable) = stable_candidates(&mixed, "0.22.3");
        assert!(candidates.is_empty());
        assert!(!saw_stable);

        // 窗口里重新出现正式版：候选按 feed 顺序返回，且不再需要兜底
        mixed.push((
            "webview2-v0.22.4".to_string(),
            "2026-10-12T00:00:00Z".to_string(),
        ));
        let (candidates, saw_stable) = stable_candidates(&mixed, "0.22.3");
        assert_eq!(
            candidates,
            vec![(
                "webview2-v0.22.4".to_string(),
                "2026-10-12T00:00:00Z".to_string()
            )]
        );
        assert!(saw_stable);
    }

    /// 回归：rc/beta 与手动测试 tag 既不参与更新判定，也不影响「窗口里有正式版」的判定。
    #[test]
    fn stable_candidates_skips_prerelease_and_junk_tags() {
        let releases = vec![
            ("webview2-v0.23.0-rc.1".to_string(), "t1".to_string()),
            ("test-main-42".to_string(), "t2".to_string()),
            ("webview2-v0.22.3".to_string(), "t3".to_string()),
            ("webview2-v0.22.2".to_string(), "t4".to_string()),
        ];
        let (candidates, saw_stable) = stable_candidates(&releases, "0.22.3");
        assert!(candidates.is_empty());
        assert!(saw_stable);

        let (candidates, saw_stable) = stable_candidates(&releases, "0.22.2");
        assert_eq!(
            candidates,
            vec![("webview2-v0.22.3".to_string(), "t3".to_string())]
        );
        assert!(saw_stable);
    }

    /// `/releases/latest` 的最终 URL → tag；落到非 tag 页面时必须返回 None，不能猜一个 tag
    /// （无正式版时该端点 404，退回自身 URL 就是这种情况）。
    #[test]
    fn parse_latest_tag_reads_redirect_target() {
        assert_eq!(
            parse_latest_tag("https://github.com/x/y/releases/tag/webview2-v0.22.3").as_deref(),
            Some("webview2-v0.22.3")
        );
        assert_eq!(
            parse_latest_tag("https://github.com/x/y/releases/tag/webview2-v0.22.3?expanded=true")
                .as_deref(),
            Some("webview2-v0.22.3")
        );
        assert_eq!(
            parse_latest_tag("https://github.com/x/y/releases/latest"),
            None
        );
        assert_eq!(
            parse_latest_tag("https://github.com/x/y/releases/tag/"),
            None
        );
    }

    /// 回归：`releases.atom` 不接受 `?page=`（实测第 2/3 页与第 1 页内容完全相同），夜间版
    /// 占满 10 条窗口后只能靠 HTML 列表页枚举历史正式版。解析要按页面顺序去重，不能把
    /// `releases/download/...` 之类的链接当成 tag，遇到空 tag 也不能原地打转。
    #[test]
    fn parse_release_listing_tags_extracts_unique_tags_in_order() {
        let html = r#"
            <a href="/x/y/releases/tag/nightly-20261007">n</a>
            <a href="/x/y/releases/tag/nightly">alias</a>
            <a href="/x/y/releases/tag/webview2-v0.22.3">a</a>
            <a href="/x/y/releases/tag/webview2-v0.22.3">dup</a>
            <a href="/x/y/releases/tag/webview2-v0.22.2?expanded=true">b</a>
            <a href="/x/y/releases/download/webview2-v0.22.2/x.dmg">asset</a>
        "#;
        assert_eq!(
            parse_release_listing_tags(html),
            vec![
                "nightly-20261007",
                "nightly",
                "webview2-v0.22.3",
                "webview2-v0.22.2"
            ]
        );
        assert!(parse_release_listing_tags("").is_empty());
        assert!(parse_release_listing_tags(r#"<a href="/x/y/releases">list</a>"#).is_empty());
        assert!(parse_release_listing_tags(r#"<a href="/x/y/releases/tag/">x</a>"#).is_empty());
    }

    /// 回归：`/releases/latest` 只给一个 tag，它缺当前平台资产时要能继续枚举更旧的正式版。
    /// 候选过滤规则与 feed 路径一致，且必须剔除已经试过的 tag（否则会重复请求同一页面）。
    #[test]
    fn listed_stable_candidates_filters_and_skips_tried_tags() {
        let tags: Vec<String> = [
            "nightly-20261007",
            "nightly",
            "webview2-v0.23.0-rc.1",
            "test-main-42",
            "webview2-v0.22.3",
            "webview2-v0.22.2",
            "webview2-v0.22.1",
        ]
        .iter()
        .map(|tag| tag.to_string())
        .collect();
        let skip = vec!["webview2-v0.22.3".to_string()];
        assert_eq!(
            listed_stable_candidates(&tags, "0.22.0", &skip),
            vec![
                ("webview2-v0.22.2".to_string(), String::new()),
                ("webview2-v0.22.1".to_string(), String::new()),
            ]
        );
        // 不高于当前版本的一个都不返回：此时「没有更新」才是正确结论
        assert!(listed_stable_candidates(&tags, "0.22.3", &skip).is_empty());
    }

    /// 回归：release 页面里第一个 ISO 时间戳才是发布时间；同页展示用的
    /// `2026-10-06 15:28:28 UTC`（提交时间，非 ISO）不能被当成发布日期。
    #[test]
    fn parse_published_at_skips_display_only_datetimes() {
        let html = r#"<relative-time datetime="2026-10-06T16:11:01Z">last week</relative-time>
            <relative-time datetime="2026-10-06 15:28:28 UTC">committed</relative-time>"#;
        assert_eq!(
            parse_published_at(html).as_deref(),
            Some("2026-10-06T16:11:01Z")
        );
        // 页面结构变化时返回 None（调用方退回空串 → 界面显示 `-`），不猜一个时间
        assert_eq!(parse_published_at("<p>no datetime</p>"), None);
        assert_eq!(
            parse_published_at(r#"<p datetime="2026-10-06 15:28:28 UTC">x</p>"#),
            None
        );
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn stale_atom_candidate_is_skipped_and_canonical_tag_is_selected() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let repo = format!("http://{}", listener.local_addr().unwrap());
        let asset = pick_asset(
            &["app.AppImage", "app.deb", "app.rpm", "app.dmg", "app.exe"].map(str::to_string),
        )
        .unwrap();
        let digest = format!("sha256:{}", "c".repeat(64));
        let assets = format!(
            r#"<li><a href="/releases/download/v0.35.12/{asset}">{asset}</a><span>{digest}</span></li>"#
        );
        let feed = r#"<feed><entry><link href="/releases/tag/webview2-v0.35.13"/><updated>2026-12-15T09:00:19Z</updated></entry><entry><link href="/releases/tag/v0.35.12"/><updated>2026-12-15T11:10:09Z</updated></entry></feed>"#;
        let server = tokio::spawn(async move {
            for (path, status, body) in [
                ("/releases.atom", "200 OK", feed),
                (
                    "/releases/expanded_assets/webview2-v0.35.13",
                    "404 Not Found",
                    "",
                ),
                (
                    "/releases/expanded_assets/v0.35.12",
                    "200 OK",
                    assets.as_str(),
                ),
            ] {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut line = String::new();
                socket.read_line(&mut line).await.unwrap();
                assert!(line.starts_with(&format!("GET {path} ")), "{line}");
                loop {
                    line.clear();
                    assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                socket.get_mut().write_all(format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ).as_bytes()).await.unwrap();
            }
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let release = fetch_latest_release_from(&client, &repo, "0.35.11")
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(release.tag, "v0.35.12");
        assert_eq!(release.version, "0.35.12");
        assert_eq!(release.asset_name, asset);
        assert_eq!(release.digest.as_deref(), Some(digest.as_str()));
        assert_eq!(
            release.url,
            format!("{repo}/releases/download/v0.35.12/{asset}")
        );
    }

    /// 联网真实数据校验（默认 `#[ignore]`，不进 CI 门禁；CI 机器不依赖外网）。
    ///
    /// 手动运行：`cargo test --lib -- --ignored live_github_release_pages_are_parseable`
    /// 依次验证正式版更新链路依赖的 5 个端点——atom feed、`/releases/latest` 重定向、
    /// tag 页面发布时间、expanded_assets 资产清单、releases 列表页翻页。
    #[tokio::test]
    #[ignore = "联网测试：需手动 --ignored 运行，会访问真实 GitHub 页面"]
    async fn live_github_release_pages_are_parseable() {
        let client = reqwest::Client::builder()
            .user_agent("dsh-tauri-update-check-test")
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .expect("构建测试用 HTTP 客户端失败");
        let fetch = |url: String| {
            let client = client.clone();
            async move {
                let response = client.get(url).send().await.expect("请求失败");
                assert!(response.status().is_success(), "HTTP {}", response.status());
                response.text().await.expect("读取正文失败")
            }
        };

        // 1) atom feed 仍能解析出 entry，且候选里的 tag 全部通过 is_stable 过滤
        let feed = fetch(format!("{REPO_URL}/releases.atom")).await;
        let entries = parse_atom_entries(&feed);
        assert!(
            !entries.is_empty(),
            "atom feed 解析不出 entry：页面结构可能已变化"
        );
        let (candidates, _) = stable_candidates(&entries, "0.0.0");
        assert!(
            candidates.iter().all(|(tag, _)| is_stable_tag(tag)),
            "候选里混进了非正式版：{candidates:?}"
        );

        let release = fetch_latest_release_from(&client, REPO_URL, "0.0.0")
            .await
            .expect("检查本渠道发布失败")
            .expect("找不到本渠道安装包");
        let tag = release.tag;
        assert!(is_stable_tag(&tag), "{tag} 不是本渠道正式版");

        // 3) tag 页面能解析出发布时间
        let page = fetch(format!("{REPO_URL}/releases/tag/{tag}")).await;
        assert!(
            parse_published_at(&page).is_some(),
            "解析不出 {tag} 的发布时间"
        );

        // 4) expanded_assets 页面能列出该 release 的资产文件名
        let assets = fetch(format!("{REPO_URL}/releases/expanded_assets/{tag}")).await;
        let names = extract_asset_names(&assets, &tag);
        assert!(!names.is_empty(), "{tag} 的资产页解析不出文件名");

        // 5) 列表页能翻到更旧的正式版（兜底路径的枚举入口）
        let listing = fetch(format!("{REPO_URL}/releases?page=1")).await;
        let listed =
            listed_stable_candidates(&parse_release_listing_tags(&listing), "0.0.0", &[]);
        assert!(!listed.is_empty(), "列表页里找不到本渠道正式版");
    }
}
