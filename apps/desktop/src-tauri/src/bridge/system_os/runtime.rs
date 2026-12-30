//! Harness 健康检查、输出进度、所有权复核与运行时诊断信息。

use crate::bridge::error::IpcError;
use crate::config;
use crate::service::core;
use crate::AppHandle;

/// 健康检查（通过 Rust 代理，避免 WebView CORS 问题）
#[tauri::command]
#[specta::specta]
pub async fn proxy_health_check(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<crate::service::workflow::HealthCheck, IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    crate::service::workflow::proxy_health_check(&ctx, ctx.port(&app_handle))
        .await
        .map_err(IpcError::from_legacy)
}

/// Harness 子进程已写出的 stdout 行数；前端用它判断启动是否仍在推进。
#[tauri::command]
#[specta::specta]
pub fn harness_output_progress(app_handle: AppHandle, window: crate::Window) -> u64 {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    crate::service::workflow::harness_output_progress(&ctx)
}

/// 就绪提交窗口的 ownership 复核：只读后端进程槽位与启动守卫，不发 HTTP。
///
/// 失败时返回与探测路径同一条 `HARNESS_NOT_OWNED` 信号，错误页据此识别进程退出。
#[tauri::command]
#[specta::specta]
pub fn harness_ownership(
    app_handle: AppHandle,
    window: crate::Window,
) -> Result<(), IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    crate::service::workflow::recheck_ownership(&ctx).map_err(IpcError::from_legacy)
}

/// 运行时/版本/诊断信息（侧边栏展示）
#[tauri::command]
#[specta::specta]
pub async fn get_runtime_info(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<config::RuntimeInfo, IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    let port = ctx.port(&app_handle);
    let mut info = config::runtime_info(&app_handle, port, Some(ctx.profile()));
    info.dsh_version = core::active_version(&app_handle).or(info.dsh_version);
    Ok(info)
}
