use super::error::IpcError;
use crate::AppHandle;
use serde_json::Value;
use tauri::Manager;

#[tauri::command]
#[specta::specta]
pub async fn remote(
    window: crate::Window,
    app_handle: AppHandle,
    method: String,
    payload: Option<Value>,
) -> Result<Value, IpcError> {
    crate::desktop::remote::call(&window, &app_handle, &method, payload).await
}

#[tauri::command]
#[specta::specta]
pub fn get_remote_shell_state(
    webview: crate::Webview,
) -> Result<Option<crate::desktop::window::RemoteShellState>, IpcError> {
    crate::desktop::window::require_shell(&webview)?;
    Ok(crate::desktop::window::remote_shell_state(
        webview.app_handle(),
        webview.window().label(),
    ))
}

#[tauri::command]
#[specta::specta]
pub async fn navigate_remote_harness(
    app: AppHandle,
    webview: crate::Webview,
    machine_id: Option<String>,
    seq: Option<u64>,
) -> Result<(), IpcError> {
    crate::desktop::remote::navigate_harness(app, webview, machine_id, seq).await
}

#[tauri::command]
#[specta::specta]
pub fn remote_bridge_ping() -> String {
    "ok".to_string()
}

/// 打开（已开则聚焦）当前档案的远端窗口。
///
#[tauri::command]
#[specta::specta]
pub async fn remote_open_window(
    window: crate::Window,
    app_handle: AppHandle,
    machine_id: String,
) -> Result<(), IpcError> {
    crate::desktop::remote::open_window(window, app_handle, machine_id).await
}
