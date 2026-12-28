use super::*;

pub fn tray<R: Runtime>(app: &crate::AppHandle<R>) -> tauri::Result<()> {
    #[cfg(target_os = "linux")]
    if let Err(error) = build_tray(app) {
        log::warn!("[tray] LINUX_TRAY_FAILED: {error}");
        retry_tray_on_watcher(app.clone());
    }
    #[cfg(not(target_os = "linux"))]
    build_tray(app)?;
    Ok(())
}

#[cfg(target_os = "linux")]
pub(super) fn retry_tray_on_watcher<R: Runtime>(app: crate::AppHandle<R>) {
    let spawned = std::thread::Builder::new()
        .name("linux-tray-watcher".into())
        .spawn(move || {
            use zbus::MatchRule;
            use zbus::blocking::{Connection, MessageIterator};
            use zbus::message::Type;

            let connection = match Connection::session() {
                Ok(connection) => connection,
                Err(error) => {
                    log::warn!("[tray] LINUX_TRAY_WATCH_FAILED: {error}");
                    return;
                }
            };
            let Ok(watcher) = zbus::names::BusName::try_from("org.kde.StatusNotifierWatcher")
            else {
                return;
            };
            let Ok(rule) = (|| {
                Ok::<_, zbus::Error>(
                    MatchRule::builder()
                        .msg_type(Type::Signal)
                        .sender("org.freedesktop.DBus")?
                        .interface("org.freedesktop.DBus")?
                        .member("NameOwnerChanged")?
                        .add_arg("org.kde.StatusNotifierWatcher")?
                        .build(),
                )
            })() else {
                return;
            };
            let Ok(mut signals) = MessageIterator::for_match_rule(rule, &connection, Some(4))
            else {
                return;
            };
            let dbus = match zbus::blocking::fdo::DBusProxy::new(&connection) {
                Ok(dbus) => dbus,
                Err(error) => {
                    log::warn!("[tray] LINUX_TRAY_WATCH_FAILED: {error}");
                    return;
                }
            };
            match dbus.name_has_owner(watcher) {
                Ok(true) => {
                    if build_tray(&app).is_ok() {
                        return;
                    }
                }
                Ok(false) => {}
                Err(error) => log::warn!("[tray] LINUX_TRAY_WATCH_FAILED: {error}"),
            }
            for signal in &mut signals {
                let Ok(signal) = signal else {
                    break;
                };
                let Ok((_, _, new_owner)) = signal.body().deserialize::<(String, String, String)>()
                else {
                    continue;
                };
                if !new_owner.is_empty() && build_tray(&app).is_ok() {
                    return;
                }
            }
            log::warn!("[tray] LINUX_TRAY_WATCH_FAILED: watcher signal stream closed");
        });
    if let Err(error) = spawned {
        log::warn!("[tray] LINUX_TRAY_WATCH_FAILED: {error}");
    }
}

pub(super) fn build_tray<R: Runtime>(app: &crate::AppHandle<R>) -> tauri::Result<()> {
    #[cfg(target_os = "macos")]
    let icon = tauri::image::Image::from_bytes(include_bytes!("../../../icons/macos-tray.png"))?;
    #[cfg(not(target_os = "macos"))]
    let Some(icon) = app.default_window_icon().cloned() else {
        log::warn!("[tray] default window icon unavailable, skipping tray construction");
        return Ok(());
    };

    let open_label = crate::config::i18n::t("menu.open_panel");
    let copy_login_link_label = crate::config::i18n::t("menu.copy_login_link");
    let quit_label = crate::config::i18n::t("menu.quit");
    let menu = Menu::with_items(
        app,
        &[
            &MenuItem::with_id(app, "open", open_label, true, None::<&str>)?,
            &MenuItem::with_id(
                app,
                "copy-login-link",
                copy_login_link_label,
                true,
                None::<&str>,
            )?,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "quit", quit_label, true, None::<&str>)?,
        ],
    )?;

    fn handle_menu_event<R: Runtime>(app: &crate::AppHandle<R>, event: &MenuEvent) {
        match tray_action(event.id().as_ref()) {
            TrayAction::Open => show_main_window(app),
            TrayAction::CopyLoginLink => {
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    let outcome = crate::bridge::system_os::copy_login_link_for_window(
                        &app,
                        MAIN_WINDOW_LABEL,
                    )
                    .await;
                    match outcome {
                        Ok(()) => log::info!("[tray] login link copied to clipboard"),
                        Err(error) => log::warn!("[tray] COPY_LOGIN_LINK_FAILED: {error}"),
                    }
                });
            }
            TrayAction::Quit => {
                app.exit(0);
            }
            TrayAction::Ignore => {}
        }
    }

    fn handle_tray_icon_event<R: Runtime>(tray: &tauri::tray::TrayIcon<R>, event: &TrayIconEvent) {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            show_main_window(tray.app_handle());
        }
    }

    // macOS 上不给托盘项设 tooltip：NSStatusItem 处于不可见状态（菜单栏图标被系统挤进
    // 不可见区、或被收起）时，对应 tooltip 收不到 mouseExited，会滞留成一块悬浮在产品名
    // 上的小药丸（NSToolTip 窗口，窗口层级 103），无视 app 前后台盖在其它窗口上面。
    // 托盘菜单里已有「打开面板 / 退出」，这个 tooltip 不提供额外信息。
    #[cfg(target_os = "macos")]
    let _ = TrayIconBuilder::new()
        .icon(icon)
        .icon_as_template(true)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| handle_menu_event(app, &event))
        .on_tray_icon_event(move |tray, event| handle_tray_icon_event(tray, &event))
        .build(app)?;

    #[cfg(not(target_os = "macos"))]
    let _ = TrayIconBuilder::new()
        .icon(icon)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .tooltip(crate::desktop::product_name(app))
        .on_menu_event(move |app, event| handle_menu_event(app, &event))
        .on_tray_icon_event(move |tray, event| handle_tray_icon_event(tray, &event))
        .build(app)?;

    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TrayAction {
    Open,
    CopyLoginLink,
    Quit,
    Ignore,
}

pub(super) fn tray_action(id: &str) -> TrayAction {
    match id {
        "open" => TrayAction::Open,
        "copy-login-link" => TrayAction::CopyLoginLink,
        "quit" => TrayAction::Quit,
        _ => TrayAction::Ignore,
    }
}

#[cfg(test)]
pub(super) mod tray_tests {
    use super::super::{TrayAction, tray_action};

    #[test]
    fn tray_menu_routes_each_item_to_its_action() {
        assert_eq!(tray_action("open"), TrayAction::Open);
        assert_eq!(tray_action("copy-login-link"), TrayAction::CopyLoginLink);
        assert_eq!(tray_action("quit"), TrayAction::Quit);
        assert_eq!(tray_action("copy-login-link-extra"), TrayAction::Ignore);
        assert_eq!(tray_action("desktop-copy-run-logs"), TrayAction::Ignore);
    }
}
