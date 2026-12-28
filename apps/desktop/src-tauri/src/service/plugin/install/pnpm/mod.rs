//! pnpm 选版与版本探测：store 主版本感知（pnpm 10 与 11 的 store 布局互不兼容）、
//! 用户 pnpm 探测（注入桌面端选定 Node 的 PATH，见 issue #182；stdin 关闭、wait/
//! cleanup 全程有界监控，见 probe 机制）、捆绑版按需补齐下载，以及服务启动时的
//! `DSH_PREFER_BUNDLED_PNPM` 决策（启动阶段不触发下载）。
//!
//! 探测只是「优先复用用户 pnpm」的优化：探测进程被强杀并回收干净后的失败
//! （超时/读管道失败/broken shim）一律降级为 `Ok(None)`，由 [`ensure_pnpm`] 回退
//! 捆绑版 pnpm；只有进程状态无法确认时才 fail-closed 返回 `Err`（issue #449）。

#[cfg(test)]
use crate::app_services::AppServices;
use crate::app_services::{PluginServices, ensure_services};
use crate::{AppHandle, Window};
use crate::config;
use crate::service::cli;
use crate::service::download;
use crate::service::download::Installable;
use std::ffi::OsString;
use std::io::Read;
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::{ Emitter};
use super::acquire_process_lock;
use super::new_process_owner;
use super::profile_dir;
use super::PidGuard;
use super::PreinstallLogPayload;
use super::ProcessOwner;
pub(crate) const MIN_TRUSTED_PNPM_MAJOR: u32 = 10;
#[cfg(windows)]
const WINDOWS_SPACE_PROBE_ARG: &str = "--config.dsh-probe=with space";
const PNPM_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const PNPM_PROBE_CLEANUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const PNPM_PROBE_REAP_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(25);
const PNPM_PROBE_LIVENESS_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);
pub(super) async fn ensure_pnpm(
    ctx: &crate::service::workflow::instances::ProfileCtx,
    app_handle: &AppHandle,
    window: &Window,
    owner: ProcessOwner,
) -> Result<bool, String> {
    // 档案 node_modules 由哪份 pnpm store 创建（.modules.yaml 的 storeDir 原文）
    let recorded_store = profile_store_dir(ctx, app_handle);
    let node = crate::service::workflow::node_executable(app_handle)?;
    let bin_dir = cli::get_bin_dir(app_handle);
    let user_pnpm = cli::find_user_pnpm(app_handle);
    // 探测必须与安装子进程同 cwd：两者都会读项目级 pnpm 配置（含 pnpmfile 钩子）。
    let install_cwd = crate::service::core::active_core_dir(app_handle);

    // 1) store 记录已知 → 优先选「pnpm 自己解析出的 store」与记录一致的那份。
    //    判据必须是 store 路径：pnpm 12 的 store 版本仍是 v11，拿 CLI 主版本比
    //    store 目录号会永远判不匹配，于是每次安装都清空元数据全量重建（issue #1663）。
    if let Some(recorded) = recorded_store.as_deref() {
        let store_base = strip_store_version(recorded);
        let user_store = match &user_pnpm {
            Some(pnpm) => {
                pnpm_store_path_at_bounded(
                &ensure_services(app_handle).plugin,
                    pnpm,
                    &store_base,
                    &install_cwd,
                    Some(&node),
                    Some(&bin_dir),
                    owner,
                )
                .await?
            }
            None => None,
        };
        if user_pnpm.is_some()
            && user_store
                .as_deref()
                .is_some_and(|resolved| store_paths_equal(recorded, resolved))
            // store 版本 ≥ 10 时，能解析到这份 store 的 pnpm 必然满足 MIN_TRUSTED
            //（store 版本随 pnpm 10/11 才进入 v10/v11；pnpm 9 的 store 是 v3）。
            // 更老的 store 记录不能只凭路径一致就跳过版本策略。
            && parse_store_version_from_store_dir(recorded)
                .is_some_and(|version| version >= MIN_TRUSTED_PNPM_MAJOR)
        {
            log::info!("Reusing user-installed pnpm matching profile store: {recorded}");
            return Ok(false);
        }

        let bundled = config::get_pnpm_binary_path(app_handle);
        let bundled_present = bundled.exists();
        let mut bundled_compat = StoreCompat::Unknown;
        if bundled_present {
            bundled_compat =
                bundled_pnpm_store_compat(app_handle, recorded, &install_cwd, owner).await?;
            if bundled_compat == StoreCompat::Matches {
                log::info!("Using bundled pnpm matching profile store: {recorded}");
                return Ok(true);
            }
        }

        // 2) 没有 store 一致的 pnpm → 沿用既有选版策略：用户 pnpm ≥ 10 优先，否则
        //    捆绑版。只有「将要使用的 pnpm 明确解析到另一份 store」时才清空元数据；
        //    探测失败不构成重建依据（issue #1663：误判会把 240 个包当全新安装重建）。
        let user_major = match &user_pnpm {
            Some(pnpm) => {
                pnpm_major_version_at_bounded(&ensure_services(app_handle).plugin, pnpm,
                    Some(&node), Some(&bin_dir), owner).await?
            }
            None => None,
        };
        let user_compat = match user_store.as_deref() {
            Some(resolved) => store_compat(recorded, Some(resolved), user_major),
            None => store_compat(recorded, None, user_major),
        };
        let prefer_bundled = match user_major {
            Some(major) if major >= MIN_TRUSTED_PNPM_MAJOR => false,
            Some(major) => {
                log::warn!(
                    "User pnpm major {major} < {MIN_TRUSTED_PNPM_MAJOR} (missing autoInstallPeers/workspace-root semantics), using bundled pnpm"
                );
                true
            }
            None => {
                log::warn!(
                    "User pnpm version not detectable (broken/blocked shim?), using bundled pnpm"
                );
                true
            }
        };

        if prefer_bundled {
            if !bundled_present {
                ensure_bundled_pnpm(app_handle, window).await?;
                bundled_compat =
                    bundled_pnpm_store_compat(app_handle, recorded, &install_cwd, owner).await?;
            }
            reset_modules_metadata_if_store_differs(
                ctx, app_handle, window, recorded, bundled_compat,
            );
            return Ok(true);
        }
        reset_modules_metadata_if_store_differs(ctx, app_handle, window, recorded, user_compat);
        if user_compat == StoreCompat::Unknown {
            log::warn!(
                "Could not confirm the user pnpm store matches the profile record {recorded}; keeping profile modules metadata"
            );
        }
        return Ok(false);
    }

    // 3) store 记录未知（全新档案/未装过依赖）→ 用户 pnpm ≥ 10 优先，否则捆绑版
    let user_major = match &user_pnpm {
        Some(pnpm) => {
            pnpm_major_version_at_bounded(&ensure_services(app_handle).plugin, pnpm, Some(&node),
                Some(&bin_dir), owner).await?
        }
        None => None,
    };
    match user_major {
        Some(major) if major >= MIN_TRUSTED_PNPM_MAJOR => {
            log::info!("Reusing user-installed pnpm (major {major}) for plugin install");
            return Ok(false);
        }
        Some(major) => {
            log::warn!(
                "User pnpm major {major} < {MIN_TRUSTED_PNPM_MAJOR} (missing autoInstallPeers/workspace-root semantics), using bundled pnpm"
            );
        }
        None => {
            log::warn!(
                "User pnpm version not detectable (broken/blocked shim?), using bundled pnpm"
            );
        }
    }

    // 捆绑版已存在 → 直接用（零额外下载）；否则下载。
    ensure_bundled_pnpm(app_handle, window).await?;
    Ok(true)

}
/// 确保捆绑版 pnpm 已就绪：已安装直接复用，缺失时下载并落盘（仅安装阶段调用）。
async fn ensure_bundled_pnpm(app_handle: &AppHandle, window: &Window) -> Result<(), String> {
    if config::get_pnpm_binary_path(app_handle).exists() {
        return Ok(());
    }

    let _ = crate::bridge::events::emit(&(*window).clone(), crate::bridge::events::PreinstallLog(PreinstallLogPayload {
            line: "[pnpm] bundled pnpm not found, downloading before plugin install".to_string(),
        }));

    let tracker = download::ProgressTracker::new(window, 2);
    let url = download::Pnpm.get_download_url()?;
    let name = url.split('/').next_back().unwrap_or(&url).to_string();
    let buffer = download::download_file(&tracker, url)
        .await
        .map_err(|e| format!("PNPM_DOWNLOAD_FAILED: {e}"))?;
    download::verify_sha256(&ensure_services(app_handle).download, &buffer, config::PNPM_SHA256)
        .map_err(|e| format!("PNPM_INTEGRITY_FAILED: {e}"))?;
    let dest = download::Pnpm.get_install_path(app_handle);

    download::ensure_extract(&tracker, name, buffer, dest.clone())
        .await
        .map_err(|e| format!("PNPM_EXTRACT_FAILED: {e}"))?;
    // 捆绑 pnpm 落盘后，该依赖的安装根即托管根（映射表随之更新）。
    config::dependencies::record(app_handle, config::dependencies::DEP_PNPM, Some(dest));

    let _ = crate::bridge::events::emit(&(*window).clone(), crate::bridge::events::PreinstallLog(PreinstallLogPayload {
            line: "[pnpm] bundled pnpm ready".to_string(),
        }));
    Ok(())
}
/// 捆绑版 pnpm 的主版本（读 `dependencies/pnpm/package.json` 的 version 字段）；
/// 未安装或清单缺失返回 None。
///
/// 供 [`ensure_pnpm`] 选版与 [`crate::service::plugin::verify`] 的修复选版共用（store 主版本匹配）。
pub(crate) fn bundled_pnpm_major(app_handle: &AppHandle) -> Option<u32> {
    bundled_pnpm_major_at(&config::get_pnpm_install_path(app_handle))
}
pub(crate) fn bundled_pnpm_major_at(pnpm_root: &Path) -> Option<u32> {
    let content = std::fs::read_to_string(pnpm_root.join("package.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&content).ok()?;
    value
        .get("version")?
        .as_str()?
        .split('.')
        .next()?
        .parse()
        .ok()
}
/// 服务启动阶段的 `DSH_PREFER_BUNDLED_PNPM` 决策：store 主版本已知时只在捆绑版
/// 匹配且用户版不匹配时强制捆绑版（否则用户版会 `ERR_PNPM_UNEXPECTED_STORE`）；
/// store 未知时用户 pnpm ≥ 10 优先，否则强制捆绑版。启动阶段绝不触发下载，
/// 捆绑版未安装即返回 false（交由用户 pnpm）。
pub(crate) async fn harness_prefer_bundled_pnpm(
    ctx: &crate::service::workflow::instances::ProfileCtx,
    app_handle: &AppHandle,
) -> Result<bool, String> {
    let services = &ensure_services(app_handle).plugin;
    let cache = &ensure_services(app_handle).caches.pnpm_version_cache;
    let cache_file = config::pnpm_version_cache_path(app_handle);
    harness_prefer_bundled_pnpm_from(
        services,
        Some(cache),
        Some(&cache_file),
        &profile_dir(app_handle, ctx.profile()),
        &config::get_pnpm_install_path(app_handle),
        &config::get_pnpm_binary_path(app_handle),
        cli::find_user_pnpm(app_handle).as_deref(),
        &crate::service::workflow::node_executable(app_handle)?,
        &cli::get_bin_dir(app_handle),
    )
    .await
}
pub(crate) async fn harness_prefer_bundled_pnpm_from(
    services: &PluginServices,
    pnpm_version_cache: Option<&std::sync::Mutex<Option<(config::PnpmVersionIdentity, Option<u32>)>>>,
    cache_file: Option<&Path>,
    profile_dir: &Path,
    pnpm_root: &Path,
    pnpm_binary: &Path,
    user_pnpm: Option<&Path>,
    node: &Path,
    bin_dir: &Path,
) -> Result<bool, String> {
    let pnpm_binary_owned = pnpm_binary.to_path_buf();
    let profile_dir_owned = profile_dir.to_path_buf();
    let pnpm_root_owned = pnpm_root.to_path_buf();
    let user_pnpm_owned = user_pnpm.map(Path::to_path_buf);
    let Some((store_major, key)) = tokio::task::spawn_blocking(move || {
        if !pnpm_binary_owned.exists() {
            return None;
        }
        let store_major = profile_store_major_at(&profile_dir_owned);
        if store_major.is_some_and(|store| bundled_pnpm_major_at(&pnpm_root_owned) != Some(store)) {
            return None;
        }
        // 与 NodeVersionIdentity 同款磁盘身份键（路径 + len + mtime）：先查内存缓存，
        // 再查 $DSH_HOME 下的轻量落盘缓存，全新冷启动也能省一次子进程探测。
        let key = user_pnpm_owned.and_then(|pnpm| {
            let path = dunce::canonicalize(pnpm).ok()?;
            let meta = std::fs::metadata(&path).ok()?;
            meta.is_file()
                .then_some((path, meta.len(), meta.modified().ok()?))
        });
        Some((store_major, key))
    })
    .await
    .map_err(|e| format!("PNPM_PREFER_PROBE_TASK: {e}"))?
    else {
        return Ok(false);
    };
    let mem_cached = pnpm_version_cache.and_then(|cache| {
        let guard = cache.lock().unwrap_or_else(|error| error.into_inner());
        match (guard.as_ref(), &key) {
            (Some((cached_key, Some(major))), Some(current)) if cached_key == current => {
                Some(*major)
            }
            _ => None,
        }
    });
    let cached = match mem_cached {
        Some(major) => Some(major),
        None => match (&key, cache_file) {
            (Some(key), Some(cf)) => {
                let cf_owned = cf.to_path_buf();
                let key_owned = key.clone();
                tokio::task::spawn_blocking(move || {
                    version_cache::load_disk_pnpm_major(Some(cf_owned.as_path()), &key_owned)
                })
                .await
                .unwrap_or(None)
            }
            _ => None,
        },
    };
    let user_major = match cached {
        Some(major) => {
            if let (Some(cache), Some(key)) = (pnpm_version_cache, key) {
                *cache.lock().unwrap_or_else(|error| error.into_inner()) =
                    Some((key, Some(major)));
            }
            Some(major)
        }
        None => {
            let major = match user_pnpm {
                Some(pnpm) => {
                    pnpm_major_version_at_bounded(services, pnpm, Some(node), Some(bin_dir),
                        new_process_owner())
                        .await?
                }
                None => None,
            };
            // 只缓存确定成功的探测；超时/降级为 None 的结果既不入内存也不落盘。
            if let (Some(cache), Some(key), Some(major)) = (pnpm_version_cache, &key, major) {
                *cache.lock().unwrap_or_else(|error| error.into_inner()) =
                    Some((key.clone(), Some(major)));
            }
            if let (Some(key), Some(major), Some(cf)) = (&key, major, cache_file) {
                let cf_owned = cf.to_path_buf();
                let key_owned = key.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    version_cache::save_disk_pnpm_major(Some(cf_owned.as_path()), &key_owned, major);
                })
                .await;
            }
            major
        }
    };
    Ok(match store_major {
        Some(store) => user_major != Some(store),
        None => !matches!(user_major, Some(major) if major >= MIN_TRUSTED_PNPM_MAJOR),
    })
}

mod probe;
mod store_compat;
mod version_cache;
#[cfg(test)]
mod tests;

pub use probe::*;
pub use store_compat::*;
