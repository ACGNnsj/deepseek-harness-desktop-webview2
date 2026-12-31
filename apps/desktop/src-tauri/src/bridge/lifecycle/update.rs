//! Harness 核心更新检查与目录修复判定（薄 IPC adapter，核心编排位于 `service::workflow::provisioning`）。

use crate::AppHandle;
use crate::bridge::error::IpcError;
use crate::service::download::npm;
use crate::service::workflow::provisioning;

/// 静默检查是否有新版 Harness 可用（只查不装，供进入页面后后台调用）。
#[tauri::command]
#[specta::specta]
pub async fn check_dsh_update(
    app_handle: AppHandle,
) -> Result<Option<npm::UpdateInfo>, IpcError> {
    let host = provisioning::TauriProvisioningHost::for_app(&app_handle);
    provisioning::check_dsh_update(&host)
        .await
        .map_err(IpcError::from)
}

/// Linux 目录核心仍是无 provenance 标记的旧 npm/pnpm 安装时，检查是否真有可用的 pkg 目录产物。
#[tauri::command]
#[specta::specta]
pub async fn pkg_directory_repair_pending(app_handle: AppHandle) -> bool {
    let host = provisioning::TauriProvisioningHost::for_app(&app_handle);
    provisioning::pkg_directory_repair_pending(&host).await
}
