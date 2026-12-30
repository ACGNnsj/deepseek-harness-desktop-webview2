//! Harness 服务进程启停、补丁层修复与运行时就绪判断。

use crate::bridge::error::IpcError;
use crate::config;
use crate::service::core;
use crate::service::download::{self, Installable};
use crate::service::workflow;
use crate::AppHandle;

/// 启动 Harness 服务
#[tauri::command]
#[specta::specta]
pub async fn launch_harness(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<(), IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    workflow::launch(&ctx, app_handle)
        .await
        .map_err(IpcError::from_legacy)
}

/// 停止 Harness 服务
#[tauri::command]
#[specta::specta]
pub async fn shutdown_harness(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<(), IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    workflow::stop(&ctx, app_handle)
        .await
        .map_err(IpcError::from_legacy)
}

/// 重启 Harness 服务
#[tauri::command]
#[specta::specta]
pub async fn restart_harness(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<(), IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    workflow::restart(&ctx, app_handle)
        .await
        .map_err(IpcError::from_legacy)
}

/// 隔离解析失败的补丁层：当前档案层 + home 层（错误页「隔离损坏的补丁文件」入口）。
///
/// 补丁文件只改名保存（`.broken-<时间戳>`），内容原样保留，用户修好语法后改回原名
/// 即可恢复；不切档案、不动插件。只要有损坏层没能移走就返回错误，前端不重启——否则
/// 会立刻回到同一个解析失败。
#[tauri::command]
#[specta::specta]
pub async fn quarantine_broken_patch_layers(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<crate::service::plugin::PatchQuarantineReport, IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    let report = crate::service::plugin::quarantine_active_patch_layers(&ctx, &app_handle);
    if report.has_failures() {
        return Err(crate::service::plugin::quarantine_failure_message(&report).into());
    }
    Ok(report)
}

/// 移除补丁层里解析不到包的 `insert` 条目（错误页「移除悬空条目」入口）。
///
/// 与 [`quarantine_broken_patch_layers`] 的区别：语法错误只能整层隔离，悬空条目
/// 可以精确定位——只剥离判定为悬空的 insert 项，同一条目里的其它 insert、其它
/// 条目与其它配置原样保留。用户手写的补丁层绝不无声丢失：改写前先复制成
/// `<原名>.bak-<时间戳>` 备份，备份路径回传前端提示。
///
/// 判定规则与启动前预检完全一致（见 `service::plugin::patch_entries`），因此本命令
/// 移除的正是预检报出的那批条目；没有可移除项时返回空报告，前端照常重启。
#[tauri::command]
#[specta::specta]
pub async fn strip_unresolved_patch_entries(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<crate::service::plugin::PatchEntryStripReport, IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    crate::service::plugin::strip_active_unresolved_entries(&ctx, &app_handle)
        .map_err(IpcError::from_legacy)
}

/// 获取当前 Harness 服务状态
#[tauri::command]
#[specta::specta]
pub fn get_dsh_status(
    app_handle: AppHandle,
    window: crate::Window,
) -> workflow::status::Status {
    let ctx = workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    workflow::status::get_status(&ctx)
}

/// 运行时文件是否已全部在盘（Dsh / pnpm / npm；Windows 还要求 Git 可用，
/// 纯本地检查、无网络）。
///
/// 判定条件与 `install_dependencies` 的「启动自愈」捷径完全一致：桌面端自更新
/// （MSI 强杀进程）后 store 可能被复位或损坏显示「未安装」，但运行时文件其实
/// 已就绪——此时前端跳过安装/下载界面，交给 install_dependencies 内部自愈
/// 补记 installed 后直接启动，避免自动重开时闪现误导用户的安装界面。
#[tauri::command]
#[specta::specta]
pub async fn runtime_ready(app_handle: AppHandle) -> Result<bool, IpcError> {
    core::recover_interrupted_pkg_commits(&app_handle).await;
    tauri::async_runtime::spawn_blocking(move || {
        download::Dsh.check_installed(&app_handle)
            && download::Npm.check_installed(&app_handle)
            && download::Pnpm.check_installed(&app_handle)
            && config::git_runtime_ready(&app_handle)
    })
    .await
    .map_err(|e| IpcError::from(format!("RUNTIME_READY_TASK: {e}")))
}
