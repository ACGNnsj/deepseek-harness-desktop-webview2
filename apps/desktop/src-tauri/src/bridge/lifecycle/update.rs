//! Harness 核心更新检查与目录修复判定（薄 IPC adapter，核心编排位于 `service::workflow::provisioning`）。

use crate::AppHandle;
use crate::bridge::error::IpcError;
use crate::service::download::npm;
use crate::service::workflow::provisioning;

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
    let host = provisioning::TauriProvisioningHost::for_app(app_handle);
    provisioning::check_dsh_update(&host)
        .await
        .map_err(IpcError::from)
}

/// Linux 目录核心仍是无 provenance 标记的旧 npm/pnpm 安装时，检查是否真有可用的 pkg 目录产物。
///
/// 只在确实能修复时返回 true；最新 pkg release 取不到、或已装版本高于最新且无对应 pkg 发布时
/// 返回 false，避免把会保留的旧槽位反复当作待安装。runtime_ready 自身保持纯本地判定。
#[tauri::command]
#[specta::specta]
pub async fn pkg_directory_repair_pending(app_handle: AppHandle) -> bool {
    let host = provisioning::TauriProvisioningHost::for_app(app_handle);
    provisioning::pkg_directory_repair_pending(&host).await
}
