use crate::app_services::ensure_services;

const PROTECTED_LIMIT: usize = 32;

#[derive(Default)]
pub(crate) struct ClipboardState {
    protected: Vec<String>,
}

impl ClipboardState {
    fn protect(&mut self, text: String) {
        if self.protected.contains(&text) {
            return;
        }
        if self.protected.len() >= PROTECTED_LIMIT {
            self.protected.remove(0);
        }
        self.protected.push(text);
    }

    fn hides(&self, text: &str) -> bool {
        self.protected.iter().any(|credential| credential == text)
    }
}

fn visible_clipboard_text(text: Option<String>, state: &ClipboardState) -> Option<String> {
    match text {
        Some(text) if state.hides(&text) => None,
        other => other,
    }
}

#[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
fn write_text<R: tauri::Runtime>(app: &crate::AppHandle<R>, text: String) -> Result<(), String> {
    // Linux 一律交给长期存活的 owner 线程。即使设置了 WAYLAND_DISPLAY，arboard 在
    // Wayland data-control 初始化失败时也会回退到 X11；只按环境变量判断会在短期
    // Clipboard 释放时丢掉尚未被剪贴板管理器接管的 X11 内容。
    #[cfg(target_os = "linux")]
    {
        let wayland_session = std::env::var_os("WAYLAND_DISPLAY").is_some();
        match super::x11_owner::write(app, text.clone()) {
            Ok(()) => Ok(()),
            // owner 线程拿不到可用后端时，纯 Wayland 会话仍尝试当前线程的 arboard。
            Err(_) if wayland_session => {
                let mut clipboard = arboard::Clipboard::new()
                    .map_err(|error| format!("CLIPBOARD_TEXT_ACCESS: {error}"))?;
                clipboard
                    .set_text(text)
                    .map_err(|error| format!("CLIPBOARD_TEXT_WRITE: {error}"))
            }
            Err(error) => Err(error),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut clipboard = arboard::Clipboard::new()
            .map_err(|error| format!("CLIPBOARD_TEXT_ACCESS: {error}"))?;
        clipboard
            .set_text(text)
            .map_err(|error| format!("CLIPBOARD_TEXT_WRITE: {error}"))
    }
}

pub(crate) async fn read_text(app_handle: crate::AppHandle) -> Result<Option<String>, String> {
    tokio::task::spawn_blocking(move || {
        let services = ensure_services(&app_handle);
        let state = services
            .desktop
            .clipboard_state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut clipboard =
            arboard::Clipboard::new().map_err(|error| format!("CLIPBOARD_TEXT_ACCESS: {error}"))?;
        let text = match clipboard.get_text() {
            Ok(text) => Some(text),
            Err(arboard::Error::ContentNotAvailable) => None,
            Err(error) => return Err(format!("CLIPBOARD_TEXT_READ: {error}")),
        };
        Ok(visible_clipboard_text(text, &state))
    })
    .await
    .map_err(|error| format!("CLIPBOARD_TEXT_TASK: {error}"))?
}

pub(crate) async fn write_text_async(
    app_handle: crate::AppHandle,
    text: String,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        let services = ensure_services(&app_handle);
        let _state = services
            .desktop
            .clipboard_state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        write_text(&app_handle, text)
    })
    .await
    .map_err(|error| format!("CLIPBOARD_TEXT_TASK: {error}"))?
}

pub(crate) async fn write_protected_clipboard_text<R: tauri::Runtime>(
    text: String,
    app_handle: &crate::AppHandle<R>,
) -> Result<(), String> {
    let app_handle = app_handle.clone();
    tokio::task::spawn_blocking(move || {
        let services = ensure_services(&app_handle);
        let mut state = services
            .desktop
            .clipboard_state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        write_text(&app_handle, text.clone())?;
        state.protect(text);
        Ok(())
    })
    .await
    .map_err(|error| format!("CLIPBOARD_TEXT_TASK: {error}"))?
}

#[cfg(test)]
mod tests {
    use super::{ClipboardState, PROTECTED_LIMIT, visible_clipboard_text};

    #[test]
    fn every_protected_login_link_stays_hidden_from_clipboard_readers() {
        let first = "http://127.0.0.1:3080/?token=first".to_string();
        let second = "http://127.0.0.1:3081/?token=second".to_string();
        let mut state = ClipboardState::default();
        state.protect(first.clone());
        state.protect(second.clone());
        assert_eq!(visible_clipboard_text(Some(first.clone()), &state), None);
        assert_eq!(
            visible_clipboard_text(Some(second.clone()), &state),
            None
        );
        assert_eq!(
            visible_clipboard_text(Some("plain text".into()), &state),
            Some("plain text".to_string())
        );
        assert_eq!(
            visible_clipboard_text(Some(first), &ClipboardState::default()),
            Some("http://127.0.0.1:3080/?token=first".to_string())
        );
        assert_eq!(visible_clipboard_text(None, &state), None);
        for index in 0..PROTECTED_LIMIT + 4 {
            state.protect(format!("http://127.0.0.1:3080/?token={index}"));
        }
        assert_eq!(state.protected.len(), PROTECTED_LIMIT);
        assert!(state.hides(&format!(
            "http://127.0.0.1:3080/?token={}",
            PROTECTED_LIMIT + 3
        )));
    }
}
