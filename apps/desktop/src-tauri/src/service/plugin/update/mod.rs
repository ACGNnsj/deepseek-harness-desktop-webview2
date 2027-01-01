//! 插件更新可用性检测（参考 dsh-market 的 `updates.ts`，但去掉「桌面端」耦合）。
//!
//! 每个已安装插件按其在 profile `package.json` 中的依赖 spec 判断：
//! - `catalog:` / `catalog:<name>` → 先换成 `pnpm-workspace.yaml` 里 catalog 条目的
//!   真实 spec 再判定（见 [`effective_spec`]）：catalog 依赖在档案里一律写成
//!   `catalog:`，不换就会被当成 registry 依赖——条目指向 git 提交的插件会去和 npm
//!   的 latest 比较，lock 里的提交也失去归属依据；
//! - `link:` / `file:` 本地依赖 → 永不视为有更新；
//! - git 类型（`github:` / `git+https://github.com/…` / `https://codeload.github.com/…`）
//!   → 用 pnpm-lock.yaml 里记录的 codeload 提交 SHA 对比 GitHub 跟踪目标：
//!   git spec 显式声明 `#ref` 时跟踪该 tag / branch / SHA，未声明时跟踪 HEAD；
//!   镜像安装写入的 codeload archive URL 记录的是当前安装提交，更新源仍是 HEAD；
//! - 其余（registry）→ 用 npm registry 的 `latest` dist-tag 与已装版本做语义化比较，
//!   `latest > installed` 才视为有更新（避免把 `latest` 指向更旧版本误判为可升级）。
//!
//! 与 market 相同的兜底：任何一次判定失败都报告「无更新」，绝不因一次网络抖动或
//! 404 让整个插件管理器不可用；结果按 (id, 代理, spec, 版本, Git 锁定提交) 缓存 30 分钟
//! （TTL），期间
//! 重复调用直接命中缓存、不重复打网络。缓存缺失/未判定时 `update_available=false`，
//! 前端由 `refresh_plugin_updates` 在挂载后补齐，因此首次展示短暂无按钮、随后自动
//! 出现——这正好保证「不是常驻按钮」，只有确有更新（或异常修复）时才展示升级入口。

use crate::app_services::ensure_services;
use crate::service::workflow::instances::ProfileCtx;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::AppHandle;

mod remote;
mod spec;

#[cfg(test)]
mod tests;

pub(crate) use remote::fetch_json;
pub(crate) use spec::encode_registry_name;

use remote::compute_update;
use spec::{extract_github_target, read_locked_commits, read_specs};

use super::installed::profile_dir;
use super::watch::DshPlugin;

/// 更新判定结果的缓存 TTL（与 dsh-market 一致：30 分钟）
const UPDATES_TTL: Duration = Duration::from_secs(30 * 60);

/// 单条更新判定结果
#[derive(Debug, Clone)]
pub struct UpdateInfo {
    /// 是否确有更新（`true` = 有可升级的新版本/新提交）
    pub update_available: bool,
    /// 语义化判定得到的「最新版本」（npm 分支为 registry latest，git 分支为跟踪目标 SHA）
    pub latest: Option<String>,
}

pub(crate) struct CacheEntry {
    info: UpdateInfo,
    at: Instant,
}

fn cache(services: &crate::app_services::PluginServices) -> &Mutex<HashMap<String, CacheEntry>> {
    &services.update_cache
}

/// 缓存键包含请求使用的代理，防止切换代理后复用旧失败或被旧请求回填覆盖。
fn cache_key(
    id: &str,
    spec: &str,
    version: &str,
    locked: &HashMap<String, String>,
    proxy_url: &str,
) -> String {
    let locked_commit = extract_github_target(spec)
        .and_then(|_| locked.get(id))
        .map(String::as_str)
        .unwrap_or_default();
    format!("{id}\u{0}{proxy_url}\u{0}{spec}\u{0}{version}\u{0}{locked_commit}")
}

/// 探测缓存里该插件的「最新版本」；没探测过或缓存里没有它时返回 `None`。
///
/// 升级「以 0 退出但版本没动」时需要知道本该装到哪个版本：发布时长豁免是按精确
/// `包名@版本` 写的，没有目标版本就给不出可授权的条目。这里只读缓存、不新发请求
/// （探测由 [`refresh`] 统一负责），仅采信当前代理下的结果。
pub(crate) fn known_latest(
    _ctx: &ProfileCtx,
    app_handle: &AppHandle,
    id: &str,
) -> Option<String> {
    let proxy_url = crate::config::get_store_dat_setting(app_handle).proxy_url;
    cached_latest(&cache(&ensure_services(app_handle).plugin).lock().unwrap_or_else(|e| e.into_inner()), id, &proxy_url)
}

fn cached_latest(cache: &HashMap<String, CacheEntry>, id: &str, proxy_url: &str) -> Option<String> {
    let prefix = format!("{id}\u{0}{proxy_url}\u{0}");
    cache
        .iter()
        .filter(|(key, _)| key.starts_with(&prefix))
        .max_by_key(|(_, entry)| entry.at)
        .and_then(|(_, entry)| entry.info.latest.clone())
}

// ---------------------------------------------------------------------------
// 读取安装态（spec / 版本 / 锁定提交）
// ---------------------------------------------------------------------------


// ---------------------------------------------------------------------------
// 对外接口
// ---------------------------------------------------------------------------

/// 把缓存里的已知判定合并进插件列表（`get_dsh_plugins` 用）。缓存缺失时保持
/// `update_available=false`（未判定，由前端随后 `refresh_plugin_updates` 补齐）。
pub fn apply_cache(ctx: &ProfileCtx, app_handle: &AppHandle, plugins: &mut [DshPlugin]) {
    let specs = read_specs(ctx, app_handle);
    let locked = read_locked_commits(&profile_dir(app_handle, ctx.profile()), &specs);
    let proxy_url = crate::config::get_store_dat_setting(app_handle).proxy_url;
    let services = ensure_services(app_handle);
    let cache = cache(&services.plugin).lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    for p in plugins.iter_mut() {
        let spec = specs.get(&p.id).cloned().unwrap_or_default();
        let key = cache_key(&p.id, &spec, &p.version, &locked, &proxy_url);
        if let Some(entry) = cache.get(&key)
            && now.duration_since(entry.at) < UPDATES_TTL
        {
            p.update_available = entry.info.update_available;
            p.latest_version = entry.info.latest.clone();
        }
    }
}

/// 重新探测所有已安装插件的更新可用性（网络 + 缓存），返回带最新判定结果的完整列表。
///
/// 对已缓存且未过期的条目复用缓存；其余条目并行发请求；判定失败统一按「无更新」
/// 处理，因此即使 registry/GitHub 不可达，插件管理流程也照常可用。
pub async fn refresh(ctx: &ProfileCtx, app_handle: &AppHandle) -> Result<Vec<DshPlugin>, String> {
    let ctx_clone = ctx.clone();
    let app_clone = app_handle.clone();
    let (mut plugins, specs, locked, proxy_url) = tokio::task::spawn_blocking(move || {
        let plugins = super::watch::list(&ctx_clone, &app_clone);
        let specs = read_specs(&ctx_clone, &app_clone);
        let locked = read_locked_commits(&profile_dir(&app_clone, ctx_clone.profile()), &specs);
        let proxy_url = crate::config::get_store_dat_setting(&app_clone).proxy_url;
        (plugins, specs, locked, proxy_url)
    })
    .await
    .map_err(|e| format!("UPDATES_SCAN_JOIN: {e}"))?;
    let client = crate::config::proxy::http_client_for_proxy(
        app_handle,
        &proxy_url,
        crate::config::proxy::HttpClientConfig {
            user_agent: "deepseek-harness-desktop",
            timeout: Some(Duration::from_secs(10)),
            connect_timeout: None,
            read_timeout: None,
        },
    )
    .map_err(|e| format!("UPDATES_CLIENT: {e}"))?;

    struct Task {
        idx: usize,
        key: String,
        id: String,
        spec: String,
        version: Option<String>,
    }

    let now = Instant::now();
    let mut tasks: Vec<Task> = Vec::new();
    {
        let services = ensure_services(app_handle);
    let cache = cache(&services.plugin).lock().unwrap_or_else(|e| e.into_inner());
        for (idx, p) in plugins.iter_mut().enumerate() {
            let spec = specs.get(&p.id).cloned().unwrap_or_default();
            let key = cache_key(&p.id, &spec, &p.version, &locked, &proxy_url);
            if let Some(entry) = cache.get(&key)
                && now.duration_since(entry.at) < UPDATES_TTL
            {
                p.update_available = entry.info.update_available;
                p.latest_version = entry.info.latest.clone();
                continue;
            }
            tasks.push(Task {
                idx,
                key,
                id: p.id.clone(),
                spec,
                version: (!p.version.is_empty()).then(|| p.version.clone()),
            });
        }
    }

    // 并行发起更新判定。`client`/`locked` 只在 `join_all` 期间存活，用引用而非 move
    // 捕获（否则 FnMut 的 map 无法多次消费非 Copy 的它们）；`t` 是闭包参数、按 move
    // 进每个异步块（每个任务独立持有自己的键/下标）。
    let results = futures_util::future::join_all(tasks.into_iter().map(|t| {
        let c = &client;
        let lock = &locked;
        async move {
            let info = compute_update(c, &t.id, &t.spec, t.version.as_deref(), lock).await;
            (t.idx, t.key, info)
        }
    }))
    .await;

    let services = ensure_services(app_handle);
    let mut cache = cache(&services.plugin)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let written_at = Instant::now();
    cache.retain(|_, entry| written_at.duration_since(entry.at) < UPDATES_TTL);
    for (idx, key, info) in results {
        if let Some(p) = plugins.get_mut(idx) {
            p.update_available = info.update_available;
            p.latest_version = info.latest.clone();
        }
        cache.insert(
            key,
            CacheEntry {
                info,
                at: written_at,
            },
        );
    }

    Ok(plugins)
}

