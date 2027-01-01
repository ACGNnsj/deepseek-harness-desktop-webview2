#[cfg(target_os = "linux")]
pub(crate) mod x11_owner;

mod text;

#[cfg(windows)]
mod windows_fs_listener;

#[cfg(windows)]
mod windows_image;

pub(crate) use text::{
    ClipboardState, read_text, write_protected_clipboard_text, write_text_async,
};

#[cfg(windows)]
pub use windows_image::ClipboardPasteImage;

#[derive(serde::Serialize, specta::Type)]
pub struct ClipboardFilePath {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
}

/// `clipboard-image-state` 事件载荷（仅 Windows 广播）。
#[derive(Clone, serde::Serialize, specta::Type, tauri_specta::Event)]
pub struct ClipboardImageState(pub bool);

#[cfg(windows)]
pub async fn read_file_paths() -> Result<Vec<ClipboardFilePath>, String> {
    windows_fs_listener::read_file_paths().await
}

#[cfg(not(windows))]
pub async fn read_file_paths() -> Result<Vec<ClipboardFilePath>, String> {
    Ok(Vec::new())
}

#[cfg(windows)]
pub async fn read_native_image_state(app_handle: tauri::AppHandle) -> Result<bool, String> {
    windows_fs_listener::read_native_image_state(app_handle).await
}

#[cfg(not(windows))]
pub async fn read_native_image_state() -> Result<bool, String> {
    Ok(false)
}

#[cfg(windows)]
pub async fn read_paste_image() -> Result<tauri::ipc::Response, String> {
    windows_image::read_paste_image().await
}

#[cfg(not(windows))]
pub async fn read_paste_image() -> Result<tauri::ipc::Response, String> {
    Ok(tauri::ipc::Response::new(Vec::<u8>::new()))
}
