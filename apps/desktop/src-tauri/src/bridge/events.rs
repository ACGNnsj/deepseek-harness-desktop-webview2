//! Rust 后端发出的强类型事件清单（`tauri_specta::Event`）。
//!
//! 统一在 [`crate::bridge::bindings::events_builder`] 注册：生产挂载事件名表，
//! `pnpm gen:ipc` 导出 `apps/desktop/src/ipc/generated.ts` 的 `events.*`。
//! `tauri://*` 与前端注入脚本发出的 `dsh://*` 事件不属于后端清单，继续走 `useListen`。

use serde::Serialize;

use crate::config::DshTheme;
use crate::desktop::payload::DownloadFinishedPayload;
use crate::service::data_dir::ProgressPayload as DataDirProgressPayload;
use crate::service::download::InstallProgressPayload;
use crate::service::plugin::PreinstallCancelPayload;
use crate::service::plugin::PreinstallLogPayload;
use crate::service::plugin::recovery::PluginRecoveryInfo;
use crate::service::plugin::watch::DshPlugin;
use crate::service::update::DesktopDownloadProgress;
use crate::service::workflow::HarnessProcessExitedPayload;
use crate::service::workflow::status::Status;

/// 设置变更（序列化后的 `Setting` JSON 值）。
#[derive(Clone, Serialize, specta::Type, tauri_specta::Event)]
pub struct SettingUpdated(pub serde_json::Value);

/// 主题偏好变更。
#[derive(Clone, Serialize, specta::Type, tauri_specta::Event)]
pub struct DshThemeUpdated(pub DshTheme);

/// 当前档案的插件列表变更。
#[derive(Clone, Serialize, specta::Type, tauri_specta::Event)]
pub struct DshPluginsUpdated(pub Vec<DshPlugin>);

/// 桌面端更新包下载进度。
#[derive(Clone, Serialize, specta::Type, tauri_specta::Event)]
pub struct DesktopUpdateProgress(pub DesktopDownloadProgress);

/// Harness / 核心安装总进度。
#[derive(Clone, Serialize, specta::Type, tauri_specta::Event)]
pub struct InstallProgress(pub InstallProgressPayload);

/// Harness 子进程退出。
#[derive(Clone, Serialize, specta::Type, tauri_specta::Event)]
pub struct HarnessProcessExited(pub HarnessProcessExitedPayload);

/// 内置插件阶段事件。
#[derive(Clone, Serialize, specta::Type, tauri_specta::Event)]
pub struct InternalPluginsPhase(pub crate::service::plugin::internal::InternalPluginsPhasePayload);

/// 预装插件实时日志行。
#[derive(Clone, Serialize, specta::Type, tauri_specta::Event)]
pub struct PreinstallLog(pub PreinstallLogPayload);

/// 预装插件安装被取消。
#[derive(Clone, Serialize, specta::Type, tauri_specta::Event)]
pub struct PreinstallCancelled(pub PreinstallCancelPayload);

/// 检测到插件加载失败，前端进入恢复流程。
#[derive(Clone, Serialize, specta::Type, tauri_specta::Event)]
pub struct PluginRecoveryRequired(pub PluginRecoveryInfo);

/// 数据目录迁移 / 回滚进度。
#[derive(Clone, Serialize, specta::Type, tauri_specta::Event)]
pub struct DataDirProgress(pub DataDirProgressPayload);

/// 依赖根迁移进度。
#[derive(Clone, Serialize, specta::Type, tauri_specta::Event)]
pub struct DepsRootProgress(pub DataDirProgressPayload);

/// macOS 原生菜单动作（菜单项 id）。
#[derive(Clone, Serialize, specta::Type, tauri_specta::Event)]
pub struct MacosMenuAction(pub String);

/// macOS 原生菜单重建完成。
#[derive(Clone, Serialize, specta::Type, tauri_specta::Event)]
pub struct MacosMenuRebuilt(pub ());

/// Harness 内置下载完成。
#[derive(Clone, Serialize, specta::Type, tauri_specta::Event)]
pub struct HarnessDownloadFinished(pub DownloadFinishedPayload);

/// Harness 运行状态变更。
#[derive(Clone, Serialize, specta::Type, tauri_specta::Event)]
pub struct DshStatusUpdated(pub Status);

/// 发出强类型事件：事件名直接取自 `E::NAME`（与 `events_builder!` 导出一致），
/// 不依赖 `EventRegistry` 运行时挂载，测试用 `mock_app` 也可直接发事件。
pub fn emit<R: tauri::Runtime, H: tauri::Emitter<R> + tauri::Manager<R>, E: tauri_specta::Event + Serialize + Clone>(
    handle: &H,
    event: E,
) -> tauri::Result<()> {
    use tauri::Emitter as _;
    handle.emit(E::NAME, event)
}

/// 向指定目标发出强类型事件。
pub fn emit_to<R: tauri::Runtime, H: tauri::Emitter<R> + tauri::Manager<R>, I: Into<tauri::EventTarget>, E: tauri_specta::Event + Serialize + Clone>(
    handle: &H,
    target: I,
    event: E,
) -> tauri::Result<()> {
    use tauri::Emitter as _;
    handle.emit_to(target, E::NAME, event)
}
