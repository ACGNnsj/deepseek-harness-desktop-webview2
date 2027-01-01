use crate::app_services::{AppServices, ensure_services};
use std::sync::atomic::{AtomicU64, Ordering};
use tauri::{Manager, Runtime, WebviewUrl, WebviewWindowBuilder, ipc::Invoke};
use tauri_plugin_window_state::WindowExt;
use tauri::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

mod appearance;
mod events;
mod menu;
mod scripts;
#[cfg(test)]
mod tests;
mod tray;

pub use events::*;
pub use menu::*;
pub use tray::*;

#[cfg(any(windows, target_os = "macos"))]
use appearance::apply_shell_window_material;
#[cfg(windows)]
use appearance::apply_windows_window_icon;
use appearance::{apply_window_background, with_shell_chrome};
pub(crate) use scripts::{InjectedScript, injected_script};
pub(super) use scripts::{native_notifications_script, page_locale_script};
use scripts::{NativeNotificationsAvailable, shell_injection};

#[cfg(target_os = "macos")]
use tauri::menu::Submenu;

use crate::desktop::window::show_main_window;

pub const SHELL_NAV_HEIGHT: u32 = 44;

pub const MAIN_WINDOW_LABEL: &str = "main";

/// 由插件持久化的窗口状态位：只留尺寸、位置与最大化。
///
/// 可见性与装饰由本项目自己的壳层控制（自绘窗框、Windows 上先隐藏建窗再 show），交给插件
/// 恢复会在启动时把窗口抢先显示出来并改写装饰样式，因此刻意不纳入。
pub const WINDOW_STATE_FLAGS: tauri_plugin_window_state::StateFlags =
    tauri_plugin_window_state::StateFlags::SIZE
        .union(tauri_plugin_window_state::StateFlags::POSITION)
        .union(tauri_plugin_window_state::StateFlags::MAXIMIZED);

static EXTRA_WINDOW_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn setup(app_handle: crate::AppHandle) {
    if let Err(e) = crate::service::plugin::remove_legacy_bundled_plugins(&app_handle) {
        log::warn!("legacy bundled plugins cleanup skipped: {e}");
    }
    if let Err(e) = crate::service::migrate::heal_shadowed_bundled_plugins(&app_handle) {
        log::warn!("bundled plugin shadow self-heal skipped: {e}");
    }

    crate::service::workflow::sweep_orphan_harness(&app_handle);

    let dsh_home = crate::config::get_dsh_data_path(&app_handle);
    if let Err(e) = crate::service::migrate::heal_stale_pnpm_metadata(&dsh_home) {
        log::warn!("pnpm modules metadata self-heal skipped: {e}");
    }

    if let Err(e) = crate::service::core::retire_directory_core(&app_handle) {
        log::warn!("legacy directory core retirement skipped: {e}");
    }

    let prune_handle = app_handle.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = crate::service::core::prune_stale_slots(&prune_handle).await {
            log::warn!("stale core slot prune skipped: {e}");
        }
    });

    crate::service::profile::ensure_desktop_profile(&app_handle);

    crate::service::workflow::instances::bind_window(
        MAIN_WINDOW_LABEL,
        &crate::service::profile::active_profile(&app_handle),
    );
    crate::service::scheduler::start(&app_handle);

    crate::desktop::deep_link::init(&app_handle);

    let app_for_start = app_handle.clone();
    tauri::async_runtime::spawn(async move {
        let setting = crate::config::get_store_dat_setting(&app_for_start);
        if !setting.auto_start {
            log::debug!("auto_start disabled, skipping startup");
            return;
        }
        let ctx =
            crate::service::workflow::instances::ProfileCtx::for_window(
                &app_for_start,
                MAIN_WINDOW_LABEL,
            );
        if let Err(e) = crate::service::workflow::start(&ctx, app_for_start).await {
            log::error!("start failed: {}", e);
        }
    });

    tauri::async_runtime::spawn(async move {
        let setting = crate::config::get_store_dat_setting(&app_handle);
        if !setting.installed || !setting.cli_link_enabled {
            return;
        }
        if let Err(e) = crate::service::cli::sync_from_settings(&app_handle) {
            log::warn!("cli link self-heal failed: {e}");
        }
    });
}

pub fn build_main_window(app: &crate::AppHandle) -> tauri::Result<crate::WebviewWindow> {
    let app_handle = app.clone();

    let _geometry_restore = tauri_plugin_window_state::GeometryRestoreGuard::begin();
    let browser_script = injected_script(InjectedScript::Browser)?;
    let open_in_app_script = injected_script(InjectedScript::OpenInApp)?;

    let setting = crate::config::get_store_dat_setting(app);
    let mut webview_builder =
        WebviewWindowBuilder::new(app, MAIN_WINDOW_LABEL, WebviewUrl::App("index.html".into()))
            .title(crate::desktop::product_name(app))
            .initialization_script(browser_script)
            .initialization_script(page_locale_script(&setting))
            .initialization_script(open_in_app_script);
    if !cfg!(debug_assertions)
        || cfg!(feature = "dsh-shell-dev")
        || app.config().build.dev_url.is_none()
    {
        let injection = shell_injection(app)?;
        webview_builder = webview_builder.initialization_script(injection.source().to_owned());
    }

    #[cfg(windows)]
    let webview_builder = webview_builder.visible(false);

    let webview_builder = with_shell_chrome(app, webview_builder)?;

    let navigation_app = app.clone();
    let webview_window = webview_builder
        .on_navigation(move |url| {
            crate::desktop::window::grant_shell_origin_capability(
                &navigation_app,
                MAIN_WINDOW_LABEL,
                &url,
            );
            true
        })
        .on_new_window(move |url, _| {
            crate::desktop::window::on_new_window(app_handle.clone(), url);
            tauri::webview::NewWindowResponse::Deny
        })
        .on_download(crate::desktop::window::on_download)
        .on_permission_request(|_, kind| match kind {
            tauri::webview::PermissionKind::Microphone => tauri::webview::PermissionResponse::Allow,
            _ => tauri::webview::PermissionResponse::Default,
        })
        .on_page_load({
            let zoom_app = app.clone();
            move |window, payload| {
                if payload.event() == tauri::webview::PageLoadEvent::Finished {
                    crate::desktop::zoom::replay_zoom_on_page_load(&zoom_app, &window);
                }
            }
        })
        .build()?;
    #[cfg(windows)]
    apply_windows_window_icon(&webview_window);
    apply_window_background(app, &webview_window);
    #[cfg(any(windows, target_os = "macos"))]
    apply_shell_window_material(app, &webview_window);
    if let Err(error) = crate::desktop::zoom::apply_zoom_on_load(app, &webview_window) {
        log::warn!("[zoom] document zoom hook was not registered: {error}");
    }

    if let Err(error) = webview_window.restore_state(WINDOW_STATE_FLAGS) {
        log::warn!("[window-state] geometry restore failed: {error}");
    }
    #[cfg(windows)]
    webview_window.show()?;

    Ok(webview_window)
}

pub fn build_shell_window(
    app: &crate::AppHandle,
    label: String,
    title: &str,
    path: std::path::PathBuf,
    navigation_script: Option<&str>,
) -> tauri::Result<crate::WebviewWindow> {
    let app_handle = app.clone();
    let browser_script = injected_script(InjectedScript::Browser)?;
    let open_in_app_script = injected_script(InjectedScript::OpenInApp)?;

    let setting = crate::config::get_store_dat_setting(app);
    let mut webview_builder = with_shell_chrome(
        app,
        WebviewWindowBuilder::new(app, label, WebviewUrl::App(path))
            .title(title)
            .initialization_script(browser_script)
            .initialization_script(page_locale_script(&setting))
            .initialization_script(open_in_app_script),
    )?;
    if !cfg!(debug_assertions)
        || cfg!(feature = "dsh-shell-dev")
        || app.config().build.dev_url.is_none()
    {
        let injection = shell_injection(app)?;
        webview_builder = webview_builder.initialization_script(injection.source().to_owned());
    }

    let webview_builder = match navigation_script {
        Some(script) => webview_builder.initialization_script(script),
        None => webview_builder,
    };

    let window = webview_builder
        .on_new_window(move |url, _| {
            crate::desktop::window::on_new_window(app_handle.clone(), url);
            tauri::webview::NewWindowResponse::Deny
        })
        .on_download(crate::desktop::window::on_download)
        .on_permission_request(|_, kind| match kind {
            tauri::webview::PermissionKind::Microphone => tauri::webview::PermissionResponse::Allow,
            _ => tauri::webview::PermissionResponse::Default,
        })
        .on_page_load({
            let zoom_app = app.clone();
            move |window, payload| {
                if payload.event() == tauri::webview::PageLoadEvent::Finished {
                    crate::desktop::zoom::replay_zoom_on_page_load(&zoom_app, &window);
                }
            }
        })
        .build()?;
    #[cfg(windows)]
    apply_windows_window_icon(&window);
    apply_window_background(app, &window);
    #[cfg(any(windows, target_os = "macos"))]
    apply_shell_window_material(app, &window);

    if let Err(error) = crate::desktop::zoom::apply_zoom_on_load(app, &window) {
        log::warn!("[zoom] document zoom hook was not registered: {error}");
    }
    let _ = window.set_focus();

    Ok(window)
}

pub fn build_extra_window(
    app: &crate::AppHandle,
    path: std::path::PathBuf,
    profile: &str,
    navigation_script: Option<&str>,
) -> tauri::Result<crate::WebviewWindow> {
    let sequence = EXTRA_WINDOW_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let label = format!("window-{sequence}");
    crate::service::workflow::instances::bind_window(&label, profile);
    let result = build_shell_window(
        app,
        label.clone(),
        crate::desktop::product_name(app),
        path,
        navigation_script,
    );
    if result.is_err() {
        crate::service::workflow::instances::release_window(&label);
    }
    result
}

pub fn builder() -> tauri::Builder<tauri::Wry> {
    #[cfg(all(windows, any(not(debug_assertions), test)))]
    crate::service::workflow::set_single_instance_hooks(
        crate::service::workflow::SingleInstanceHooks {
            release: crate::desktop::single_instance::release_for_relaunch,
            reclaim: crate::desktop::single_instance::reclaim,
        },
    );
    let builder = tauri::Builder::new();

    let builder = builder
        .setup(|app| {
            let app_handle = app.handle().clone();
            crate::bridge::bindings::mount_events(&app_handle);
            crate::desktop::autostart::init(&app_handle)?;
            crate::config::detect_first_install(&app_handle);
            crate::service::update::prune_cached_installers(&app_handle);
            crate::desktop::window_effects::disable_native_transparency_once(&app_handle);
            build_main_window(&app_handle)?;
            let language = crate::config::get_store_dat_setting(&app_handle).language;
            crate::config::i18n::set_language(crate::config::i18n::lang_from_setting(&language));
            #[cfg(target_os = "macos")]
            install_macos_menu(&app_handle)?;
            tray(&app_handle)?;
            register_global_show_shortcut(&app_handle);
            setup(app_handle.clone());
            Ok(())
        })
        .on_menu_event(|app, event| handle_shell_menu_event(app, &event))
        .on_window_event(|window, event| handle_shell_window_event(window, event))
        .on_webview_event(|webview, event| handle_shell_webview_event(webview, event));

    #[cfg(all(not(windows), not(debug_assertions)))]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
        crate::desktop::window::show_main_window(app);
    }));

    let builder = builder
        .plugin(
            tauri_plugin_window_state::Builder::new()
                .with_state_flags(WINDOW_STATE_FLAGS)
                .with_filter(|label| label == MAIN_WINDOW_LABEL)
                .skip_initial_state(MAIN_WINDOW_LABEL)
                .with_legacy_store(
                    crate::config::store_dat_file_name(),
                    crate::config::STORE_WINDOW_STATE_KEY,
                    MAIN_WINDOW_LABEL,
                )
                .build(),
        )
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_http::init())
        .plugin(tauri_plugin_store::Builder::new().build())
        .plugin(tauri_plugin_os::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build());

    #[cfg(target_os = "macos")]
    // nosemgrep
    let in_app_bundle = std::env::current_exe()
        .map(|exe| exe.to_string_lossy().contains(".app/Contents/MacOS/"))
        .unwrap_or(false);
    #[cfg(not(target_os = "macos"))]
    let in_app_bundle = true;
    let builder = builder
        .manage(NativeNotificationsAvailable(in_app_bundle))
        .manage(crate::desktop::window_session::WindowRegistry::default())
        .manage(AppServices::default());
    let builder = if in_app_bundle {
        builder.plugin(tauri_plugin_notifications::init())
    } else {
        log::info!(
            "未运行在 .app 包内，跳过 tauri-plugin-notifications：macOS 的系统通知需要 .app 包，\
             打包后自动生效"
        );
        builder
    };

    let builder = builder.plugin(tauri_plugin_deep_link::init());

    builder
}
