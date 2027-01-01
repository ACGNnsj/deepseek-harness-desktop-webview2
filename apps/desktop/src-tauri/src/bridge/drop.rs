use super::error::IpcError;

#[tauri::command]
#[specta::specta]
pub async fn show_drop_error(window: crate::Window, message: String) -> Result<(), IpcError> {
    crate::desktop::drop::show_drop_error(window, message)
        .await
        .map_err(IpcError::from)
}

#[tauri::command]
pub async fn read_dropped_file_bytes(
    webview: crate::Webview,
    path: String,
) -> Result<tauri::ipc::Response, String> {
    crate::desktop::drop::read_dropped_file_bytes(webview, path).await
}
