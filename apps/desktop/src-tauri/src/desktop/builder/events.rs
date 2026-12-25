use tauri_specta::Event as _;
use super::*;

pub fn handler() -> impl Fn(Invoke) -> bool + Send + Sync + 'static {
    let handler: fn(Invoke) -> bool = tauri::generate_handler![
        crate::desktop::window::host_harness_document,
        crate::desktop::window::begin_harness_restart,
        crate::desktop::window::get_harness_restart,
        crate::desktop::window::prepare_harness_restart,
        crate::desktop::window::resume_harness_restart,
        crate::desktop::window::finish_harness_restart,
        crate::desktop::window::prepare_harness_webview,
        crate::desktop::window::release_harness_webview,
        crate::desktop::window::update_harness_webview,
        crate::desktop::window::acquire_browser_guest,
        crate::desktop::window::navigate_browser_guest,
        crate::desktop::window::browser_guest_history,
        crate::desktop::window::update_browser_guest,
        crate::desktop::window::release_browser_guest,
        crate::bridge::install_dependencies,
        crate::bridge::check_dsh_update,
        crate::bridge::launch_harness,
        crate::bridge::shutdown_harness,
        crate::bridge::restart_harness,
        crate::bridge::quarantine_broken_patch_layers,
        crate::bridge::strip_unresolved_patch_entries,
        crate::bridge::get_dsh_status,
        crate::bridge::get_task_manager_processes,
        crate::bridge::end_task_manager_process,
        crate::bridge::is_dev_build,
        crate::bridge::get_preinstall_plugins,
        crate::bridge::get_preinstall_pending,
        crate::bridge::install_preinstall_plugins,
        crate::bridge::install_plugin_specs,
        crate::bridge::inspect_plugin_specs,
        crate::bridge::get_local_plugin_hmr,
        crate::bridge::set_local_plugin_hmr,
        crate::bridge::pick_local_plugin_dir,
        crate::bridge::cancel_plugin_processes,
        crate::bridge::allow_plugin_versions,
        crate::bridge::allow_plugin_policy_versions,
        crate::bridge::skip_preinstall_plugins,
        crate::bridge::ensure_internal_plugins,
        crate::bridge::cancel_internal_plugins,
        crate::bridge::open_preinstall_repo,
        crate::bridge::get_dsh_plugins,
        crate::bridge::refresh_plugin_updates,
        crate::bridge::update_dsh_plugins,
        crate::bridge::remove_dsh_plugins,
        crate::bridge::disable_dsh_plugin,
        crate::bridge::enable_dsh_plugin,
        crate::bridge::snapshot_plugin,
        crate::bridge::snapshot_plugins,
        crate::bridge::get_plugin_backup,
        crate::bridge::restore_plugin,
        crate::bridge::delete_plugin_backup,
        crate::bridge::report_plugin_error,
        crate::bridge::detect_plugin_recovery,
        crate::bridge::upgrade_recovery_plugins,
        crate::bridge::recover_plugin,
        crate::bridge::get_profiles,
        crate::bridge::create_profile,
        crate::bridge::set_active_profile,
        crate::bridge::remove_profile,
        crate::bridge::reset_profile,
        crate::bridge::clone_profile,
        crate::bridge::analyze_profile_migration,
        crate::bridge::migrate_profile_data,
        crate::bridge::backup_profile,
        crate::bridge::export_recovery_backup,
        crate::bridge::restore_profile,
        crate::bridge::list_backups,
        crate::bridge::delete_backup,
        crate::bridge::get_cores,
        crate::bridge::set_active_core,
        crate::bridge::get_core_asar,
        crate::bridge::set_core_asar,
        crate::bridge::download_core,
        crate::bridge::install_core,
        crate::bridge::remove_core,
        crate::bridge::get_cleanup_preview,
        crate::bridge::execute_cleanup,
        crate::bridge::update_local_core,
        crate::bridge::proxy_health_check,
        crate::bridge::harness_output_progress,
        crate::bridge::harness_ownership,
        crate::bridge::get_runtime_info,
        crate::bridge::runtime_ready,
        crate::bridge::get_app_config,
        crate::bridge::update_app_config,
        crate::bridge::get_heap_limit_info,
        crate::bridge::test_proxy,
        crate::bridge::get_launch_on_login,
        crate::bridge::set_launch_on_login,
        crate::bridge::get_cli_link_status,
        crate::bridge::get_toolchain_status,
        crate::bridge::set_tool_takeover,
        crate::bridge::set_toolchain_mode,
        crate::bridge::set_toolchain_override,
        crate::bridge::cleanup_toolchain_path,
        crate::bridge::revoke_toolchain,
        crate::bridge::open_in_browser,
        crate::bridge::copy_service_url,
        crate::bridge::copy_login_link,
        crate::bridge::reveal_data_dir,
        crate::bridge::get_data_dir_status,
        crate::bridge::pick_data_dir,
        crate::bridge::list_data_dir_entries,
        crate::bridge::preview_data_dir_migration,
        crate::bridge::migrate_data_dir,
        crate::bridge::rollback_data_dir,
        crate::bridge::get_dependencies_root_status,
        crate::bridge::pick_dependencies_root,
        crate::bridge::preview_dependencies_root_migration,
        crate::bridge::migrate_dependencies_root,
        crate::bridge::reveal_in_folder,
        crate::bridge::open_dir,
        crate::bridge::read_service_logs,
        crate::bridge::read_run_logs,
        crate::bridge::clear_service_logs,
        crate::bridge::set_language,
        crate::bridge::toggle_sidebar,
        crate::bridge::get_dsh_theme,
        crate::bridge::check_desktop_update,
        crate::bridge::is_desktop_distro_managed,
        crate::bridge::download_desktop_update,
        crate::bridge::open_desktop_installer,
        crate::bridge::get_desktop_about,
        crate::bridge::open_external_url,
        crate::bridge::open_in_app,
        crate::bridge::allow_foreground_window,
        crate::bridge::read_clipboard_text,
        crate::bridge::read_clipboard_file_paths,
        crate::bridge::read_clipboard_native_image_state,
        crate::bridge::read_clipboard_paste_image,
        crate::bridge::read_dropped_file_bytes,
        crate::bridge::show_drop_error,
        crate::bridge::write_clipboard_text,
        crate::desktop::window::create_app_window,
        crate::desktop::window::activate_window,
        crate::desktop::builder::sync_view_menu,
        crate::desktop::window::quit_app,
        crate::desktop::window::toggle_devtools,
        crate::bridge::log_frontend,
        crate::bridge::log_frontend_batch,
        crate::bridge::get_force_xwayland,
        crate::bridge::set_force_xwayland,
        crate::bridge::remote::remote,
        crate::bridge::remote::navigate_remote_harness,
        crate::bridge::remote::get_remote_shell_state,
        crate::bridge::remote_bridge_ping,
        crate::bridge::remote_open_window,
    ];
    move |invoke| {
        let webview = invoke.message.webview_ref();
        let allowed = if webview.label() == webview.window().label() {
            crate::desktop::window::require_shell(webview).is_ok()
        } else {
            webview.label().starts_with("harness-")
                && guest_command_allowed(invoke.message.command())
        };
        if !allowed {
            invoke.resolver.reject("HARNESS_WEBVIEW_COMMAND_DENIED");
            return true;
        }
        handler(invoke)
    }
}

pub(super) fn guest_command_allowed(command: &str) -> bool {
    matches!(
        command,
        "is_dev_build"
            | "acquire_browser_guest"
            | "navigate_browser_guest"
            | "browser_guest_history"
            | "update_browser_guest"
            | "release_browser_guest"
            | "open_external_url"
            | "open_in_app"
            | "allow_foreground_window"
            | "get_force_xwayland"
            | "set_force_xwayland"
            | "remote_bridge_ping"
            | "remote_open_window"
            | "create_app_window"
            | "read_clipboard_text"
            | "read_clipboard_file_paths"
            | "read_clipboard_native_image_state"
            | "read_clipboard_paste_image"
            | "read_dropped_file_bytes"
            | "show_drop_error"
            | "write_clipboard_text"
            | "report_plugin_error"
    )
}

#[cfg(test)]
#[test]
pub(super) fn guest_command_scope_preserves_plugin_actions_and_blocks_shell_control() {
    assert!(guest_command_allowed("create_app_window"));
    assert!(guest_command_allowed("acquire_browser_guest"));
    assert!(guest_command_allowed("navigate_browser_guest"));
    assert!(guest_command_allowed("browser_guest_history"));
    assert!(guest_command_allowed("update_browser_guest"));
    assert!(guest_command_allowed("release_browser_guest"));
    assert!(guest_command_allowed("open_in_app"));
    assert!(guest_command_allowed("read_clipboard_text"));
    assert!(guest_command_allowed("read_clipboard_file_paths"));
    assert!(guest_command_allowed("read_clipboard_native_image_state"));
    assert!(guest_command_allowed("read_clipboard_paste_image"));
    assert!(guest_command_allowed("read_dropped_file_bytes"));
    assert!(guest_command_allowed("show_drop_error"));
    assert!(guest_command_allowed("write_clipboard_text"));
    assert!(guest_command_allowed("report_plugin_error"));
    for command in [
        "host_harness_document",
        "prepare_harness_webview",
        "release_harness_webview",
        "update_harness_webview",
        "install_dependencies",
        "quit_app",
        "set_local_plugin_hmr",
        "open_in_browser",
        "copy_login_link",
    ] {
        assert!(!guest_command_allowed(command));
    }
}

pub(super) fn register_global_show_shortcut(app: &crate::AppHandle) {
    use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
    #[cfg(target_os = "macos")]
    let accelerator = "Command+Alt+Shift+D";
    #[cfg(not(target_os = "macos"))]
    let accelerator = "Control+Alt+Shift+D";
    let result = app
        .global_shortcut()
        .on_shortcut(accelerator, |app, _shortcut, event| {
            if event.state == ShortcutState::Pressed {
                crate::utils::show_main_window(app);
            }
        });
    match result {
        Ok(()) => log::info!("[shortcut] global show registered: {accelerator}"),
        Err(error) => log::warn!("[shortcut] global show unavailable ({accelerator}): {error}"),
    }
}

pub(super) fn stop_harness_after_window_destroyed(
    app: crate::AppHandle,
    profile: String,
    intentional_close: bool,
) {
    let explicit_exit =
        intentional_close || crate::EXIT_REQUESTED.load(std::sync::atomic::Ordering::SeqCst);
    let keep_running = !crate::service::workflow::should_stop_on_window_destroyed(explicit_exit);
    if keep_running {
        log::warn!(
            "WINDOW_DESTROYED: keeping detached Harness alive after unexpected UI loss (profile={profile})"
        );
        return;
    }
    // 记下这次停服请求：主动关窗走到 Exit 时 code 为 None，必须靠此标记
    // 让同步停服兜底执行；意外销毁走上面的 return，行为不变。异步任务无论
    // 执行停服还是跳过（获取状态转换失败、档案仍有窗口）都必须清掉标记，
    // 避免残留标记让应用存续期间的后续非显式退出误停 Harness。
    crate::WINDOW_DESTROYED_STOP_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
    let ctx = crate::service::workflow::instances::ProfileCtx::for_profile(profile.clone());
    tauri::async_runtime::spawn(async move {
        if let Ok(_transition) = crate::service::workflow::acquire_core_transition(&
            ensure_services(&app).workflow).await
            && !crate::service::workflow::instances::is_attached(&profile)
        {
            let _ = crate::service::workflow::stop(&ctx, app).await;
        }
        crate::WINDOW_DESTROYED_STOP_REQUESTED.store(false, std::sync::atomic::Ordering::SeqCst);
    });
}

pub(super) fn handle_shell_menu_event(app: &crate::AppHandle, event: &tauri::menu::MenuEvent) {
    match event.id().as_ref() {
        "desktop-toggle-sidebar"
        | "desktop-toggle-right-panel"
        | "desktop-open-terminal"
        | "desktop-search-chats"
        | "desktop-zoom-in"
        | "desktop-zoom-out"
        | "desktop-zoom-reset"
        | "desktop-reload-page"
        | "desktop-task-manager" => {
            if let Some(window) = app
                .windows()
                .into_values()
                .find(|window| window.is_focused().unwrap_or(false))
                && let Err(error) =
                    crate::bridge::events::MacosMenuAction(event.id().as_ref().to_string())
                        .emit_to(&(*app).clone(), window.label())
            {
                log::warn!("[menu] failed to emit View action: {error}");
            }
        }
        "desktop-documentation" | "desktop-feedback" | "desktop-harness-feedback" => {
            let windows = app.windows();
            let target = help_menu_window_label(
                windows
                    .values()
                    .map(|window| (window.label(), window.is_focused().unwrap_or(false))),
            );
            if let Some(label) = target {
                if let Err(error) = crate::bridge::events::MacosMenuAction(event.id().as_ref().to_string())
                    .emit_to(&(*app).clone(), label) {
                    log::warn!("[menu] failed to emit Help action: {error}");
                }
            } else {
                log::warn!("[menu] HELP_WINDOW_NOT_FOUND");
            }
        }
        #[cfg(target_os = "macos")]
        "desktop-fullscreen" => {
            if let Some(window) = app
                .windows()
                .into_values()
                .find(|window| window.is_focused().unwrap_or(false))
            {
                if let Err(error) = window
                    .is_fullscreen()
                    .and_then(|is_fullscreen| window.set_fullscreen(!is_fullscreen))
                {
                    log::warn!("[menu] FULLSCREEN_TOGGLE_FAILED: {error}");
                }
            }
        }
        "desktop-config"
        | "desktop-profiles"
        | "desktop-plugins"
        | "desktop-harness"
        | "desktop-about"
        | "desktop-copy-run-logs"
        | "desktop-toggle-devtools"
        | "desktop-check-update"
        | "desktop-restart"
        | "desktop-keyboard-shortcuts"
        | "desktop-new-window"
        | "desktop-new-chat"
        | "desktop-open-folder" => {
            let windows = app.windows();
            let target = menu_action_window_label(
                windows
                    .values()
                    .map(|window| (window.label(), window.is_focused().unwrap_or(false))),
            );
            if let Some(label) = target {
                if let Err(error) = crate::bridge::events::MacosMenuAction(event.id().as_ref().to_string())
                    .emit_to(&(*app).clone(), label) {
                    log::warn!("[menu] failed to emit macOS menu action: {error}");
                }
            } else {
                log::warn!("[menu] MENU_WINDOW_NOT_FOUND: {}", event.id().as_ref());
            }
        }
        _ => {}
    }
}

pub(super) fn handle_shell_window_event(window: &crate::Window, event: &tauri::WindowEvent) {
    match event {
        tauri::WindowEvent::CloseRequested { api, .. } => {
            if window.label() != MAIN_WINDOW_LABEL {
                crate::desktop::window_session::mark_intentional_close(
                    window.app_handle(),
                    window.label(),
                );
                return;
            }
            let close_action =
                crate::config::get_store_dat_setting(window.app_handle()).close_action;
            if close_action == crate::config::CLOSE_ACTION_QUIT {
                window.app_handle().exit(0);
                return;
            }
            api.prevent_close();
            #[cfg(target_os = "macos")]
            {
                crate::desktop::activation::on_window_hidden(window, &close_action);
                if let Err(error) = window.app_handle().hide() {
                    crate::desktop::activation::set_regular_policy(window.app_handle());
                    log::error!("[activation] APP_HIDE_FAILED: {error}");
                }
            }
            #[cfg(not(target_os = "macos"))]
            let _ = window.hide();
        }
        tauri::WindowEvent::Destroyed => {
            let destroyed =
                crate::desktop::window_session::destroy_session(window.app_handle(), window.label());
            let intentional_close = destroyed
                .as_deref()
                .is_some_and(
                    crate::desktop::window_session::WindowSession::intentional_close,
                );
            if let Some(session) = destroyed {
                session.close_harness_documents();
                let guests = session.take_browser_guests(|_| true);
                crate::desktop::window::close_browser_guest_entries(
                    window.app_handle(),
                    &guests,
                );
            }
            if let Some(profile) =
                crate::service::workflow::instances::release_window(window.label())
            {
                stop_harness_after_window_destroyed(
                    window.app_handle().clone(),
                    profile,
                    intentional_close,
                );
            }
        }
        tauri::WindowEvent::Resized(_) => {
            #[cfg(target_os = "macos")]
            {
                sync_macos_fullscreen_menu(window);
                if window.label() == MAIN_WINDOW_LABEL {
                    crate::desktop::activation::on_window_resized(window);
                }
            }
        }
        #[cfg(target_os = "macos")]
        tauri::WindowEvent::Focused(true) => sync_macos_fullscreen_menu(window),
        _ => {}
    }
}

pub(super) fn handle_shell_webview_event(webview: &crate::Webview, event: &tauri::WebviewEvent) {
    let tauri::WebviewEvent::DragDrop(event) = event else {
        return;
    };
    let tauri::DragDropEvent::Drop { paths, .. } = event else {
        return;
    };
    let loopback = webview
        .url()
        .map(|url| match url.host_str() {
            Some("127.0.0.1") | Some("[::1]") | Some("localhost") => true,
            _ => false,
        })
        .unwrap_or(false);
    if !loopback {
        return;
    }
    // 签发涉及逐文件 canonicalize/open，announce 的 isDir 探测同样做
    // 文件系统往返；都放事件线程会卡住 UI（慢速共享目录），一并改到阻塞池。
    // 闭包内先签发再 announce，保证前端发起读取时授权已落盘；
    // 消费侧另有短时限等待兜底（consume_dropped_path_waiting）。
    let grant_label = webview.label().to_string();
    let grant_paths = paths.to_vec();
    let announce_webview = webview.clone();
    let grant_app = webview.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::bridge::drop::grant_dropped_paths(&grant_app, &grant_label, &grant_paths);
        let items: Vec<serde_json::Value> = grant_paths
            .iter()
            .map(|path| {
                serde_json::json!({
                    "path": path.to_string_lossy(),
                    "isDir": path.is_dir(),
                })
            })
            .collect();
        let script = format!(
            "window.__dshShellDropAnnounce && window.__dshShellDropAnnounce({})",
            serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_string())
        );
        if let Err(error) = announce_webview.eval(script) {
            log::warn!("[drop] announce failed: {error}");
        }
    });
    log::warn!("[drop] shell drop: {} paths", paths.len());
}
