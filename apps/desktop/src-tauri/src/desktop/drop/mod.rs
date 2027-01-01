mod grant;
mod identity;
mod reader;

#[cfg(test)]
mod tests;

pub(crate) use grant::{DropGrantStore, grant_dropped_paths};

use tauri::Manager;

/// 与签发侧（`handle_shell_webview_event`）一致的 loopback 判定，消费时复核，
/// 防止 webview 在授权 TTL 内被导航到非 loopback 页面后借同 label 消费授权。
pub(crate) fn is_loopback_webview(webview: &crate::Webview) -> bool {
    webview
        .url()
        .map(|url| {
            matches!(
                url.host_str(),
                Some("127.0.0.1") | Some("[::1]") | Some("localhost")
            )
        })
        .unwrap_or(false)
}

pub async fn show_drop_error(window: crate::Window, message: String) -> Result<(), String> {
    if message.is_empty() || message.len() > 4096 {
        return Err("DROP_ERROR_INVALID_MESSAGE".to_string());
    }
    rfd::AsyncMessageDialog::new()
        .set_parent(&window)
        .set_title("图片读取失败 / Image read failed")
        .set_description(&message)
        .set_level(rfd::MessageLevel::Error)
        .show()
        .await;
    Ok(())
}

pub async fn read_dropped_file_bytes(
    webview: crate::Webview,
    path: String,
) -> Result<tauri::ipc::Response, String> {
    if !is_loopback_webview(&webview) {
        return Err("DROP_BYTES_UNAUTHORIZED".to_string());
    }
    let label = webview.label().to_string();
    let app = webview.app_handle().clone();
    let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let canonical =
            dunce::canonicalize(&path).map_err(|error| format!("DROP_BYTES_STAT: {error}"))?;
        let Some(identity) = grant::consume_dropped_path_waiting(&app, &label, &canonical) else {
            return Err("DROP_BYTES_UNAUTHORIZED".to_string());
        };

        reader::read_granted_file(&canonical, identity)
    })
    .await
    .map_err(|error| format!("DROP_BYTES_TASK: {error}"))??;
    Ok(tauri::ipc::Response::new(bytes))
}
