//! 依赖安装、自愈与并发安装互斥（薄 IPC adapter，核心编排位于 `service::workflow::provisioning`）。

use crate::AppHandle;
use crate::bridge::error::IpcError;
use crate::service::workflow::{instances::ProfileCtx, provisioning};

/// 一键安装依赖（打包的 Harness 发行版 + pnpm + 私有 npm CLI）
///
/// 返回是否真正执行了安装/更新：`true` 表示本次调用落盘了运行时（前端
/// 需重启服务以加载新版本），`false` 表示未发生任何安装（已是最新、记录
/// 自愈，或 GitHub 限流无法校验完整性而保持本地安装——此时前端不应重启、
/// 也不应丢弃“有新版本”提示，而应提示稍后重试）。
///
/// 启动逻辑由前端显式调用 `launch_harness` 完成，避免重复拉起进程。
#[tauri::command]
#[specta::specta]
pub async fn install_dependencies(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<bool, IpcError> {
    let ctx = ProfileCtx::for_window(&app_handle, window.label());
    let host = provisioning::TauriProvisioningHost::for_profile(&app_handle, &ctx);
    provisioning::install_dependencies(&host)
        .await
        .map_err(IpcError::from)
}
