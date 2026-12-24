//! Harness Core 多版本与本地核心切换。
//!
//! 管理本地 CLI 核心与预打包的各个发布版本，支持切换活动核心、下载历史版本
//! 到槽位、卸载已下载的历史版本，以及通过用户包管理器 CLI 更新本地核心。

use crate::AppHandle;
use crate::service::core;

#[tauri::command]
#[specta::specta]
pub async fn get_cores(
    app_handle: AppHandle,
    core_asar: Option<bool>,
) -> Vec<core::HarnessCore> {
    core::list(&app_handle, core_asar).await
}

/// 切换活动核心（id: `local` | `app` | `app-<tag>`；持久化 + 预打包版本目录
/// 互换；自动重启由前端负责）
#[tauri::command]
#[specta::specta]
pub async fn set_active_core(
    window: crate::Window,
    app_handle: AppHandle,
    id: String,
) -> Result<core::HarnessCore, String> {
    let profile = crate::service::workflow::instances::window_profile(&app_handle, window.label());
    crate::service::workflow::instances::scope(profile, core::set_active(&app_handle, &id)).await
}

/// 下载指定 tag 的预打包核心到历史槽位（不激活；切换由 `set_active_core` 完成）
#[tauri::command]
#[specta::specta]
pub async fn download_core(
    window: crate::Window,
    app_handle: AppHandle,
    tag: String,
) -> Result<core::HarnessCore, String> {
    let profile = crate::service::workflow::instances::window_profile(&app_handle, window.label());
    crate::service::workflow::instances::scope(profile, core::download_version(&app_handle, &tag))
        .await
}

#[tauri::command]
#[specta::specta]
pub async fn install_core(
    window: crate::Window,
    app_handle: AppHandle,
    version: String,
) -> Result<core::HarnessCore, String> {
    let profile = crate::service::workflow::instances::window_profile(&app_handle, window.label());
    crate::service::workflow::instances::scope(profile, core::install_version(&app_handle, &version))
        .await
}

/// 卸载已下载的历史版本（激活中的版本不可卸载）
#[tauri::command]
#[specta::specta]
pub async fn remove_core(app_handle: AppHandle, id: String) -> Result<(), String> {
    core::remove_version(&app_handle, &id).await
}

/// 一键清理预览：旧核心槽位与 WebView 缓存的可回收量（只统计，不删除）。
#[tauri::command]
#[specta::specta]
pub async fn get_cleanup_preview(app_handle: AppHandle) -> Result<core::CleanupPreview, String> {
    core::preview_cleanup(&app_handle).await
}

/// 一键清理执行：删除全部非激活旧核心槽位与无 lease 的 WebView 缓存目录。
/// `expected_*_count` 为用户确认时预览的数量，扫描数量不一致即中止（CLEANUP_SCOPE_CHANGED）。
#[tauri::command]
#[specta::specta]
pub async fn execute_cleanup(
    app_handle: AppHandle,
    expected_old_slot_count: usize,
    expected_guest_dir_count: usize,
) -> Result<core::CleanupReport, String> {
    core::execute_cleanup(&app_handle, expected_old_slot_count, expected_guest_dir_count).await
}

/// 核心引擎当前是否以 asar 归档分发（设置 → 核心 → 高级选项）
#[tauri::command]
#[specta::specta]
pub async fn get_core_asar(app_handle: AppHandle) -> bool {
    crate::config::get_store_dat_setting(&app_handle).core_asar
}

#[tauri::command]
#[specta::specta]
pub async fn set_core_asar(
    window: crate::Window,
    app_handle: AppHandle,
    enabled: bool,
    tag: Option<String>,
) -> Result<(), String> {
    let profile = crate::service::workflow::instances::window_profile(&app_handle, window.label());
    crate::service::workflow::instances::scope(
        profile,
        core::switch_format_to(&app_handle, enabled, tag.as_deref()),
    )
    .await
}

#[tauri::command]
#[specta::specta]
pub async fn update_local_core(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<String, String> {
    let profile = crate::service::workflow::instances::window_profile(&app_handle, window.label());
    crate::service::workflow::instances::scope(profile, async move {
        core::update_local_core(app_handle).await
    })
    .await
}
