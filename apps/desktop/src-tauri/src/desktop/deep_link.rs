//! 正式版使用官方 `dsh://open`；夜间版单独注册 `dsh-nightly`，不覆盖正式版协议。

use crate::app_services::{ensure_services};
use crate::AppHandle;
use std::sync::{
    atomic::{AtomicU64, Ordering},
};
use tauri::Emitter;
use tauri_plugin_deep_link::DeepLinkExt;

fn current_scheme() -> &'static str {
    if crate::config::APP_IDENTIFIER == "dsh-tauri-nightly" {
        "dsh-nightly"
    } else {
        "dsh"
    }
}

pub fn is_open_request(url: &str) -> bool {
    let scheme = current_scheme();
    url == format!("{scheme}://open") || url == format!("{scheme}://open/")
}

pub fn is_oauth_callback(url: &str) -> bool {
    let Some(rest) = url.strip_prefix(&format!("{}://", current_scheme())) else {
        return false;
    };
    rest == "oauth/callback"
        || rest.starts_with("oauth/callback?")
        || rest.starts_with("oauth/callback/")
}

fn pending_oauth<R: tauri::Runtime>(
    app: &crate::AppHandle<R>,
) -> tauri::State<'_, crate::app_services::AppServices> {
    ensure_services(app)
}

fn emit_oauth(app: &AppHandle, webview_label: &str, entries: &[(u64, String)]) {
    for (seq, url) in entries {
        let _ = app.emit_to(
            tauri::EventTarget::webview(webview_label.to_owned()),
            "dsh-browser-open-requested",
            serde_json::json!({ "lease": "", "url": url, "seq": seq }),
        );
    }
}

fn queue_oauth(app: &AppHandle, url: &str) {
    static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);
    let entry = (NEXT_SEQ.fetch_add(1, Ordering::Relaxed), url.to_owned());
    pending_oauth(app)
        .desktop
        .pending_oauth
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .push(entry.clone());
    emit_oauth(app, crate::desktop::builder::MAIN_WINDOW_LABEL, &[entry]);
}

pub fn drain_pending_oauth(app: &AppHandle, webview_label: &str) {
    let services = pending_oauth(app);
    let entries = std::mem::take(
        &mut *services
            .desktop
            .pending_oauth
            .lock()
            .unwrap_or_else(|error| error.into_inner()),
    );
    emit_oauth(app, webview_label, &entries);
}

/// 协议注册失败只告警，不阻断启动。
pub fn init(app: &AppHandle) {
    #[cfg(any(windows, target_os = "linux"))]
    if let Err(e) = app.deep_link().register_all() {
        log::warn!("deep link register_all failed: {e}");
    }

    let handle = app.clone();
    app.deep_link().on_open_url(move |event| {
        for url in event.urls() {
            let url = url.as_str();
            if is_open_request(url) {
                crate::desktop::window::show_main_window(&handle);
            } else if is_oauth_callback(url) {
                queue_oauth(&handle, url);
                crate::desktop::window::show_main_window(&handle);
            }
        }
    });

    if let Ok(Some(urls)) = app.deep_link().get_current() {
        for url in &urls {
            if is_oauth_callback(url.as_str()) {
                queue_oauth(app, url.as_str());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{is_oauth_callback, is_open_request};

    #[test]
    fn recognizes_only_the_current_build_open_requests() {
        let nightly = crate::config::APP_IDENTIFIER == "dsh-tauri-nightly";
        assert_eq!(is_open_request("dsh://open"), !nightly);
        assert_eq!(is_open_request("dsh://open/"), !nightly);
        assert_eq!(is_open_request("dsh-nightly://open"), nightly);
        assert_eq!(is_open_request("dsh-nightly://open/"), nightly);
    }

    #[test]
    fn ignores_other_urls() {
        assert!(!is_open_request("dsh://oauth/callback"));
        assert!(!is_open_request("dsh-nightly://oauth/callback"));
        assert!(!is_open_request("dsh-nightly://open?extra=1"));
        assert!(!is_open_request(
            "https://platform.deepseek.com/dsh/authorized?login_source=desktop"
        ));
        assert!(!is_open_request(""));
    }

    #[test]
    fn recognizes_only_oauth_callbacks_of_the_current_build() {
        let nightly = crate::config::APP_IDENTIFIER == "dsh-tauri-nightly";
        assert_eq!(is_oauth_callback("dsh://oauth/callback"), !nightly);
        assert_eq!(
            is_oauth_callback("dsh://oauth/callback?code=abc&state=xyz"),
            !nightly
        );
        assert_eq!(
            is_oauth_callback("dsh-nightly://oauth/callback?code=abc"),
            nightly
        );
        assert!(!is_oauth_callback("dsh://auth/callback?code=abc"));
        assert!(!is_oauth_callback("dsh://oauth/other"));
        assert!(!is_oauth_callback(
            "https://example.com/oauth/callback"
        ));
        assert!(!is_oauth_callback(""));
    }
}
