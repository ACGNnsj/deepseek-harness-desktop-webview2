use crate::{AppHandle, Window};
#[cfg(target_os = "macos")]
use tauri::Manager;
use tauri::Runtime;

pub fn show_window<R: Runtime>(window: &Window<R>) {
    crate::desktop::activation::bring_to_front(window);
}

pub fn show_main_window<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = crate::service::workflow::shell_window(app) {
        // 关窗驻留是应用级 hide（NSApp hide:），不先 unhide 则 window.show() 不可见。
        #[cfg(target_os = "macos")]
        if let Err(error) = app.show() {
            log::warn!("[window] APP_SHOW_FAILED: {error}");
        }
        // Accessory 下 window.show() 有历史问题（tauri #5122），必须先切回 regular。
        #[cfg(target_os = "macos")]
        crate::desktop::activation::set_regular_policy(app);
        show_window(&window);
        // set_regular_policy 无条件清掉了推迟标志，全屏恢复后需按需挂回，
        // 否则用户退出全屏时 Accessory 永不生效。
        #[cfg(target_os = "macos")]
        crate::desktop::activation::rearm_pending_accessory_if_fullscreen(&window);
    } else {
        log::warn!("[window] main window not found, skip show");
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn operation_window_never_falls_back_to_another_profile() {
        use crate::service::workflow::instances;
        use tauri::Manager;
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        for label in ["main", "window-operation-test", "remote-operation-test"] {
            let window =
                tauri::WebviewWindowBuilder::new(&app, label, tauri::WebviewUrl::default())
                    .build()
                    .unwrap()
                    .as_ref()
                    .window();
            window
                .add_child(
                    tauri::webview::WebviewBuilder::new(
                        format!("guest-{label}"),
                        tauri::WebviewUrl::default(),
                    ),
                    tauri::LogicalPosition::new(0.0, 0.0),
                    tauri::LogicalSize::new(800.0, 600.0),
                )
                .unwrap();
            assert!(app.get_webview_window(label).is_none());
        }
        assert_eq!(
            crate::service::workflow::shell_window(app.handle()).unwrap().label(),
            "main"
        );
        instances::bind_window("main", "operation-main-profile");
        instances::bind_window("window-operation-test", "operation-extra-profile");
        instances::bind_window("remote-operation-test", "operation-remote-profile");
        assert!(
            crate::service::workflow::operation_window(app.handle(), "operation-missing-profile")
                .is_none()
        );
        for (profile, expected) in [
            ("operation-main-profile", Some("main")),
            ("operation-extra-profile", Some("window-operation-test")),
            ("operation-remote-profile", Some("remote-operation-test")),
            ("operation-missing-profile", None),
        ] {
            let window = crate::service::workflow::operation_window(app.handle(), profile);
            assert_eq!(window.as_ref().map(|window| window.label()), expected);
        }
        for label in ["main", "window-operation-test", "remote-operation-test"] {
            instances::release_window(label);
        }
    }
}
