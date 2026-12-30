//! 桌面端应用自身的检查与更新。
//!
//! 检查桌面端是否有新版本、下载安装包（含进度事件推送）、打开已下载的安装包，
//! 以及关于对话框信息。

use crate::bridge::error::IpcError;

use crate::service::update;
use crate::AppHandle;

/// 检查桌面端自身是否有新版本（含安装包是否已下载）
#[tauri::command]
#[specta::specta]
pub async fn check_desktop_update(
    app_handle: AppHandle,
) -> Result<Option<update::DesktopUpdateInfo>, IpcError> {
    update::check(&app_handle).await.map_err(IpcError::from_legacy)
}

/// 下载桌面端新版本安装包；已下载则直接返回。进度通过 `desktop-update-progress` 事件推送
#[tauri::command]
#[specta::specta]
pub async fn download_desktop_update(
    app_handle: AppHandle,
) -> Result<update::DesktopUpdateInfo, IpcError> {
    update::download(&app_handle).await.map_err(IpcError::from_legacy)
}

/// 打开已下载的桌面端安装包（exe/msi/dmg...，交给系统默认处理器）
#[tauri::command]
#[specta::specta]
pub async fn open_desktop_installer(app_handle: AppHandle, path: String) -> Result<(), IpcError> {
    update::open_installer(&app_handle, path).await.map_err(IpcError::from_legacy)
}

/// 是否由系统包管理器管理更新（发行版仓库构建）：前端据此提示改用包管理器更新
#[tauri::command]
#[specta::specta]
pub async fn is_desktop_distro_managed() -> bool {
    tauri::async_runtime::spawn_blocking(update::distro_managed)
        .await
        .unwrap_or_else(|e| {
            log::warn!("is_desktop_distro_managed task failed: {e}");
            false
        })
}

/// 关于对话框信息（版本 / 发布时间 / 版权 / 仓库）
#[tauri::command]
#[specta::specta]
pub async fn get_desktop_about(app_handle: AppHandle) -> Result<update::DesktopAboutInfo, IpcError> {
    Ok(update::about(&app_handle).await)
}
