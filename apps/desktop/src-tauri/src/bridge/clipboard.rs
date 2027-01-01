use super::error::IpcError;

#[cfg(windows)]
pub use crate::desktop::clipboard::ClipboardPasteImage;
pub use crate::desktop::clipboard::{ClipboardFilePath, ClipboardImageState};

#[tauri::command]
#[specta::specta]
pub async fn read_clipboard_text(app_handle: crate::AppHandle) -> Result<Option<String>, IpcError> {
    crate::desktop::clipboard::read_text(app_handle)
        .await
        .map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn read_clipboard_file_paths() -> Result<Vec<ClipboardFilePath>, IpcError> {
    crate::desktop::clipboard::read_file_paths()
        .await
        .map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn write_clipboard_text(
    app_handle: crate::AppHandle,
    text: String,
) -> Result<(), IpcError> {
    crate::desktop::clipboard::write_text_async(app_handle, text)
        .await
        .map_err(IpcError::from_legacy)
}

#[cfg(windows)]
#[tauri::command]
#[specta::specta]
pub async fn read_clipboard_native_image_state(
    app_handle: tauri::AppHandle,
) -> Result<bool, IpcError> {
    crate::desktop::clipboard::read_native_image_state(app_handle)
        .await
        .map_err(IpcError::from)
}

#[cfg(not(windows))]
#[tauri::command]
#[specta::specta]
pub async fn read_clipboard_native_image_state() -> Result<bool, IpcError> {
    crate::desktop::clipboard::read_native_image_state()
        .await
        .map_err(IpcError::from)
}

#[tauri::command]
pub async fn read_clipboard_paste_image() -> Result<tauri::ipc::Response, String> {
    crate::desktop::clipboard::read_paste_image().await
}
