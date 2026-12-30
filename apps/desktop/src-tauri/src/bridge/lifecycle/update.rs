//! Harness 核心更新检查与目录修复判定。

use crate::bridge::error::IpcError;
use super::install::plan_pkg_directory_install;
use crate::config;
use crate::service::core;
use crate::service::download::{self, Installable, npm};
use crate::AppHandle;

/// 返回当前实际选中的核心版本，不能直接读取固定预打包目录。
fn active_dsh_version(app_handle: &AppHandle) -> Option<String> {
    core::active_version(app_handle).or_else(|| config::get_dsh_version(app_handle))
}

pub(super) fn update_check_uses_pkg(core_asar: bool, uses_pkg_directory: bool) -> bool {
    core_asar || uses_pkg_directory
}

/// 比较两个版本的先后（`candidate` 相对 `baseline`）。
///
/// 两者都须能解析为语义化版本，否则返回 None——无从比较就不下结论，各调用点
/// 据此退回原行为：依赖自愈不误降级，更新提示不静音真实可用的更新。
pub(super) fn version_order(candidate: Option<&str>, baseline: Option<&str>) -> Option<std::cmp::Ordering> {
    let candidate = semver::Version::parse(candidate?).ok()?;
    let baseline = semver::Version::parse(baseline?).ok()?;
    Some(candidate.cmp(&baseline))
}

/// 该 release 是否不构成更新：不高于当前运行核心（更旧或同版本）就不提示。
///
/// 版本无从比较时返回 false，即宁可按原样提示、也不永久静音一个可能可用的更新。
pub(super) fn is_update_suppressed(latest_version: Option<&str>, active_version: Option<&str>) -> bool {
    matches!(
        version_order(latest_version, active_version),
        Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal)
    )
}

/// 静默检查是否有新版 Harness 可用（只查不装，供进入页面后后台调用）。
///
/// 判定只看「正在用的核心」：最新 release 高于它才提示。历史下载槽位不参与
/// 抑制——旧实现把槽位也算「已装」，用户下载过一次新版（哪怕没切换、或切换
/// 失败留下残槽）更新提示就被永久吞掉，只能自己去核心面板手动下载。
#[tauri::command]
#[specta::specta]
pub async fn check_dsh_update(
    app_handle: AppHandle,
) -> Result<Option<npm::UpdateInfo>, IpcError> {
    let app_clone = app_handle.clone();
    let local_state = tokio::task::spawn_blocking(move || {
        if !download::Dsh.check_installed(&app_clone) {
            return None;
        }
        if crate::service::core::format_pending(&app_clone) {
            return None;
        }
        let preview_active = active_is_preview_core(&app_clone);
        let active = active_dsh_version(&app_clone);
        let core_asar = config::get_store_dat_setting(&app_clone).core_asar;
        Some((preview_active, active, core_asar))
    })
    .await
    .map_err(|e| format!("DSH_UPDATE_LOCAL_CHECK: {e}"))?;
    let Some((preview_active, active, core_asar)) = local_state else {
        return Ok(None);
    };
    let latest = if update_check_uses_pkg(core_asar, core::directory_core_uses_pkg()) {
        match download::fetch_latest_dsh_pkg_info(&app_handle).await {
            Ok(latest) => download::parse_version_from_tag(&latest.tag),
            Err(e) => {
                log::warn!(
                    "DSH_UPDATE_CHECK_FAILED: cannot resolve the latest dsh release while running {}: {e}",
                    active.as_deref().unwrap_or_default()
                );
                return Err(e.into());
            }
        }
    } else {
        match npm::fetch_latest(&app_handle).await {
            Ok(latest) => latest,
            Err(error) => {
                log::warn!(
                    "DSH_UPDATE_CHECK_FAILED: cannot resolve the latest dsh version while running {}: {error}",
                    active.as_deref().unwrap_or_default()
                );
                return Err(error.into());
            }
        }
    };
    let Some(latest) = latest else {
        return Ok(None);
    };

    match update_prompt(preview_active, Some(latest.as_str()), active.as_deref()) {
        UpdatePrompt::Available => {
            log::info!(
                "DSH_UPDATE_AVAILABLE: latest {} outranks the active core {}",
                latest,
                active.as_deref().unwrap_or_default()
            );
            Ok(Some(npm::UpdateInfo {
                version: latest,
                core_asar,
            }))
        }
        UpdatePrompt::NotNewer => {
            log::info!(
                "Suppressing dsh update because latest {} does not outrank the active core {}",
                latest,
                active.as_deref().unwrap_or_default()
            );
            Ok(None)
        }
        UpdatePrompt::PreviewActive => {
            log::info!("Suppressing dsh update because a preview core is active");
            Ok(None)
        }
    }
}

/// Linux 目录核心仍是无 provenance 标记的旧 npm/pnpm 安装时，检查是否真有可用的 pkg 目录产物。
///
/// 只在确实能修复时返回 true；最新 pkg release 取不到、或已装版本高于最新且无对应 pkg 发布时
/// 返回 false，避免把会保留的旧槽位反复当作待安装。runtime_ready 自身保持纯本地判定。
#[tauri::command]
#[specta::specta]
pub async fn pkg_directory_repair_pending(app_handle: AppHandle) -> bool {
    core::recover_interrupted_pkg_commits(&app_handle).await;
    let app_clone = app_handle.clone();
    let installed = tokio::task::spawn_blocking(move || {
        if !core::directory_core_uses_pkg()
            || !download::Dsh.check_installed(&app_clone)
            || !core::active_is_managed_npm_directory(&app_clone)
            || core::is_pkg_directory_slot(&config::dependencies::active_root(
                &app_clone,
                config::dependencies::DEP_DSH,
            ))
        {
            return None;
        }
        core::installed_core_version(&app_clone)
    })
    .await
    .ok()
    .flatten();
    let Some(installed) = installed else {
        return false;
    };
    let latest = download::fetch_latest_dsh_pkg_info(&app_handle).await;
    let latest_fetched = latest.is_ok();
    let latest_version = latest
        .as_ref()
        .ok()
        .and_then(|info| download::parse_version_from_tag(&info.tag));
    let installed_has_pkg_release = if installed.as_str() == latest_version.as_deref().unwrap_or_default() {
        true
    } else if latest_fetched {
        core::pkg_release_tag_for_version(&app_handle, &installed)
            .await
            .ok()
            .flatten()
            .is_some()
    } else {
        false
    };
    let (target, need) = plan_pkg_directory_install(
        true,
        Some(installed.as_str()),
        Some(installed.as_str()),
        latest_version.as_deref(),
        latest_fetched,
        true,
        false,
        installed_has_pkg_release,
    );
    need && target.is_some()
}
/// 更新提示的判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UpdatePrompt {
    /// 正在用的就是预览版：不提示，也绝不覆盖用户的主动选择。
    PreviewActive,
    /// 最新 release 不高于正在用的核心（已是最新或更旧）：不提示。
    NotNewer,
    /// 有高于在用核心的 release：提示。
    Available,
}

/// 是否提示有新版核心可用。
///
/// 只看正在用的核心版本，**不看磁盘上还有哪些槽位**：历史上「最新版本已在某个
/// 已装槽位里」曾被当成「无需提示」，于是一次未切换的下载、或切换失败留下的残槽
/// 就把提示永久静音，用户只能自己去核心面板手动下载。槽位只影响「要不要重新
/// 下载」，不影响「有没有新版」这个事实。
pub(super) fn update_prompt(preview_active: bool, latest: Option<&str>, active: Option<&str>) -> UpdatePrompt {
    if preview_active {
        return UpdatePrompt::PreviewActive;
    }
    if is_update_suppressed(latest, active) {
        UpdatePrompt::NotNewer
    } else {
        UpdatePrompt::Available
    }
}

/// 当前运行的核心是否是用户主动选择的预览版（alpha/beta/preview）。
///
/// 预览版可能高于最新稳定 release，但不能把用户的选择降级成更旧的 rc：此时
/// 既不提示、也不许自动更新覆盖它。必须同时确认生效的是托管核心——本地核心
/// 生效时 store 里的 tag 属于上一次下载，拿它判定会把本地核心也一起静音。
fn active_is_preview_core(app_handle: &AppHandle) -> bool {
    if core::active_source(app_handle) != core::CoreSource::App {
        return false;
    }
    if config::get_store_dat_setting(app_handle).core_asar {
        config::get_dsh_pkg_tag(app_handle)
            .as_deref()
            .is_some_and(download::is_preview_tag)
    } else {
        active_dsh_version(app_handle)
            .as_deref()
            .is_some_and(npm::is_preview_version)
    }
}
