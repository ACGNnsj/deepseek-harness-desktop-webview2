//! Harness Core 多版本与本地核心切换。
//!
//! 管理本地 CLI 核心与预打包的各个发布版本，支持切换活动核心、下载历史版本
//! 到槽位、卸载已下载的历史版本，以及通过用户包管理器 CLI 更新本地核心。

use crate::bridge::error::IpcError;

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
) -> Result<core::HarnessCore, IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    core::set_active(&ctx, &app_handle, &id).await.map_err(IpcError::from_legacy)
}

/// 下载指定 tag 的预打包核心到历史槽位（不激活；切换由 `set_active_core` 完成）
#[tauri::command]
#[specta::specta]
pub async fn download_core(
    window: crate::Window,
    app_handle: AppHandle,
    tag: String,
) -> Result<core::HarnessCore, IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    core::download_version(&ctx, &app_handle, &tag).await.map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn install_core(
    window: crate::Window,
    app_handle: AppHandle,
    version: String,
) -> Result<core::HarnessCore, IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    core::install_version(&ctx, &app_handle, &version).await.map_err(IpcError::from_legacy)
}

/// 卸载已下载的历史版本（激活中的版本不可卸载）
#[tauri::command]
#[specta::specta]
pub async fn remove_core(app_handle: AppHandle, id: String) -> Result<(), IpcError> {
    core::remove_version(&app_handle, &id).await.map_err(IpcError::from_legacy)
}

/// 一键清理预览：旧核心槽位与 WebView 缓存的可回收量（只统计，不删除）。
#[tauri::command]
#[specta::specta]
pub async fn get_cleanup_preview(
    app_handle: AppHandle,
) -> Result<crate::desktop::cleanup::CleanupPreview, IpcError> {
    crate::desktop::cleanup::preview(&app_handle)
        .await
        .map_err(IpcError::from_legacy)
}

/// 一键清理执行：删除全部非激活旧核心槽位与无 lease 的 WebView 缓存目录。
/// `expected_*_count` 为用户确认时预览的数量，扫描数量不一致即中止（CLEANUP_SCOPE_CHANGED）。
#[tauri::command]
#[specta::specta]
pub async fn execute_cleanup(
    app_handle: AppHandle,
    expected_old_slot_count: usize,
    expected_guest_dir_count: usize,
) -> Result<crate::desktop::cleanup::CleanupReport, IpcError> {
    crate::desktop::cleanup::execute(
        &app_handle,
        expected_old_slot_count,
        expected_guest_dir_count,
    )
    .await
    .map_err(IpcError::from_legacy)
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
) -> Result<(), IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    core::switch_format_to(&ctx, &app_handle, enabled, tag.as_deref()).await.map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn update_local_core(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<String, IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    core::update_local_core(&ctx, app_handle).await.map_err(IpcError::from_legacy)
}
