//! tauri-specta IPC 绑定：事件清单单源——生产启动时挂载事件注册表（`mount_events`），
//! 测试内导出 TS 绑定到 `apps/desktop/src/ipc/generated.ts`（`pnpm gen:ipc`）；
//! CI 以漂移门禁保证生成文件与标注一致。

use tauri_specta::{collect_events, Builder};

/// 事件清单的唯一来源：生产挂载与 TS 导出共用，新增事件只改这里。
fn events_builder<R: tauri::Runtime>() -> Builder<R> {
    Builder::<R>::new().events(collect_events![
        crate::bridge::clipboard::ClipboardImageState,
        crate::desktop::window::RemoteShellStateChanged,
        crate::desktop::window::HarnessWebviewState,
        crate::desktop::window::DshBrowserGuestState,
        crate::bridge::events::SettingUpdated,
        crate::bridge::events::DshThemeUpdated,
        crate::bridge::events::DshPluginsUpdated,
        crate::bridge::events::DesktopUpdateProgress,
        crate::bridge::events::InstallProgress,
        crate::bridge::events::HarnessProcessExited,
        crate::bridge::events::InternalPluginsPhase,
        crate::bridge::events::PreinstallLog,
        crate::bridge::events::PreinstallCancelled,
        crate::bridge::events::PluginRecoveryRequired,
        crate::bridge::events::DataDirProgress,
        crate::bridge::events::DepsRootProgress,
        crate::bridge::events::MacosMenuAction,
        crate::bridge::events::MacosMenuRebuilt,
        crate::bridge::events::HarnessDownloadFinished,
        crate::bridge::events::DshStatusUpdated,
    ])
}

/// 注册事件名表：`tauri_specta::Event::emit*` 依赖它，未挂载时会 panic。
pub(crate) fn mount_events<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    events_builder::<R>().mount_events(app);
}

/// 导出前端 IPC 绑定：命令与事件清单随迁移 PR 逐步补齐（PR 1：remote/clipboard/window；PR 2：lifecycle/core/profile/updater；PR 3：plugin/config；PR 4：system_os/data_dir/backup/deps_root/task_manager/drop/builder）。
#[cfg(test)]
#[test]
fn export_ts_bindings() {
    use std::path::Path;

    use specta_typescript::{BigIntExportBehavior, Typescript};
    use tauri_specta::collect_commands;

    let builder = events_builder::<tauri::Wry>().commands(collect_commands![
        crate::bridge::remote::remote,
        crate::bridge::remote::get_remote_shell_state,
        crate::bridge::remote::navigate_remote_harness,
        crate::bridge::remote::remote_bridge_ping,
        crate::bridge::remote::remote_open_window,
        crate::bridge::clipboard::read_clipboard_text,
        crate::bridge::clipboard::read_clipboard_file_paths,
        crate::bridge::clipboard::write_clipboard_text,
        crate::bridge::clipboard::read_clipboard_native_image_state,
        crate::desktop::window::activate_window,
        crate::desktop::window::begin_harness_restart,
        crate::desktop::window::get_harness_restart,
        crate::desktop::window::prepare_harness_restart,
        crate::desktop::window::resume_harness_restart,
        crate::desktop::window::finish_harness_restart,
        crate::desktop::window::host_harness_document,
        crate::desktop::window::update_harness_webview,
        crate::desktop::window::prepare_harness_webview,
        crate::desktop::window::acquire_browser_guest,
        crate::desktop::window::navigate_browser_guest,
        crate::desktop::window::browser_guest_history,
        crate::desktop::window::update_browser_guest,
        crate::desktop::window::release_browser_guest,
        crate::desktop::window::release_harness_webview,
        crate::desktop::window::create_app_window,
        crate::desktop::window::quit_app,
        crate::desktop::window::toggle_devtools,
        crate::bridge::lifecycle::install_dependencies,
        crate::bridge::lifecycle::check_dsh_update,
        crate::bridge::lifecycle::launch_harness,
        crate::bridge::lifecycle::shutdown_harness,
        crate::bridge::lifecycle::restart_harness,
        crate::bridge::lifecycle::quarantine_broken_patch_layers,
        crate::bridge::lifecycle::strip_unresolved_patch_entries,
        crate::bridge::lifecycle::get_dsh_status,
        crate::bridge::lifecycle::runtime_ready,
        crate::bridge::core::get_cores,
        crate::bridge::core::set_active_core,
        crate::bridge::core::download_core,
        crate::bridge::core::install_core,
        crate::bridge::core::remove_core,
        crate::bridge::core::get_cleanup_preview,
        crate::bridge::core::execute_cleanup,
        crate::bridge::core::get_core_asar,
        crate::bridge::core::set_core_asar,
        crate::bridge::core::update_local_core,
        crate::bridge::profile::get_profiles,
        crate::bridge::profile::create_profile,
        crate::bridge::profile::set_active_profile,
        crate::bridge::profile::remove_profile,
        crate::bridge::profile::reset_profile,
        crate::bridge::profile::clone_profile,
        crate::bridge::profile::analyze_profile_migration,
        crate::bridge::profile::migrate_profile_data,
        crate::bridge::updater::check_desktop_update,
        crate::bridge::updater::download_desktop_update,
        crate::bridge::updater::open_desktop_installer,
        crate::bridge::updater::is_desktop_distro_managed,
        crate::bridge::updater::get_desktop_about,
        crate::bridge::plugin::get_preinstall_plugins,
        crate::bridge::plugin::install_preinstall_plugins,
        crate::bridge::plugin::cancel_plugin_processes,
        crate::bridge::plugin::install_plugin_specs,
        crate::bridge::plugin::get_local_plugin_hmr,
        crate::bridge::plugin::set_local_plugin_hmr,
        crate::bridge::plugin::inspect_plugin_specs,
        crate::bridge::plugin::allow_plugin_versions,
        crate::bridge::plugin::allow_plugin_policy_versions,
        crate::bridge::plugin::skip_preinstall_plugins,
        crate::bridge::plugin::ensure_internal_plugins,
        crate::bridge::plugin::cancel_internal_plugins,
        crate::bridge::plugin::get_preinstall_pending,
        crate::bridge::plugin::open_preinstall_repo,
        crate::bridge::plugin::get_dsh_plugins,
        crate::bridge::plugin::refresh_plugin_updates,
        crate::bridge::plugin::update_dsh_plugins,
        crate::bridge::plugin::remove_dsh_plugins,
        crate::bridge::plugin::report_plugin_error,
        crate::bridge::plugin::detect_plugin_recovery,
        crate::bridge::plugin::upgrade_recovery_plugins,
        crate::bridge::plugin::recover_plugin,
        crate::bridge::plugin::disable_dsh_plugin,
        crate::bridge::plugin::enable_dsh_plugin,
        crate::bridge::plugin::snapshot_plugin,
        crate::bridge::plugin::snapshot_plugins,
        crate::bridge::plugin::get_plugin_backup,
        crate::bridge::plugin::restore_plugin,
        crate::bridge::plugin::pick_local_plugin_dir,
        crate::bridge::plugin::delete_plugin_backup,
        crate::bridge::config::get_app_config,
        crate::bridge::config::get_heap_limit_info,
        crate::bridge::config::is_dev_build,
        crate::bridge::config::update_app_config,
        crate::bridge::config::get_launch_on_login,
        crate::bridge::config::set_launch_on_login,
        crate::bridge::config::get_cli_link_status,
        crate::bridge::config::get_toolchain_status,
        crate::bridge::config::set_tool_takeover,
        crate::bridge::config::set_toolchain_mode,
        crate::bridge::config::set_toolchain_override,
        crate::bridge::config::cleanup_toolchain_path,
        crate::bridge::config::revoke_toolchain,
        crate::bridge::config::set_language,
        crate::bridge::config::toggle_sidebar,
        crate::bridge::config::test_proxy,
        crate::bridge::config::get_dsh_theme,
        crate::bridge::config::get_force_xwayland,
        crate::bridge::config::set_force_xwayland,
        crate::bridge::system_os::proxy_health_check,
        crate::bridge::system_os::harness_output_progress,
        crate::bridge::system_os::harness_ownership,
        crate::bridge::system_os::get_runtime_info,
        crate::bridge::system_os::open_in_browser,
        crate::bridge::system_os::copy_login_link,
        crate::bridge::system_os::copy_service_url,
        crate::bridge::system_os::allow_foreground_window,
        crate::bridge::system_os::open_in_app,
        crate::bridge::system_os::reveal_in_folder,
        crate::bridge::system_os::open_dir,
        crate::bridge::system_os::reveal_data_dir,
        crate::bridge::system_os::log_frontend,
        crate::bridge::system_os::log_frontend_batch,
        crate::bridge::system_os::read_service_logs,
        crate::bridge::system_os::clear_service_logs,
        crate::bridge::system_os::read_run_logs,
        crate::bridge::system_os::open_external_url,
        crate::bridge::data_dir::get_data_dir_status,
        crate::bridge::data_dir::pick_data_dir,
        crate::bridge::data_dir::list_data_dir_entries,
        crate::bridge::data_dir::preview_data_dir_migration,
        crate::bridge::data_dir::migrate_data_dir,
        crate::bridge::data_dir::rollback_data_dir,
        crate::bridge::backup::export_recovery_backup,
        crate::bridge::backup::backup_profile,
        crate::bridge::backup::restore_profile,
        crate::bridge::backup::list_backups,
        crate::bridge::backup::delete_backup,
        crate::bridge::deps_root::pick_dependencies_root,
        crate::bridge::deps_root::get_dependencies_root_status,
        crate::bridge::deps_root::preview_dependencies_root_migration,
        crate::bridge::deps_root::migrate_dependencies_root,
        crate::bridge::task_manager::get_task_manager_processes,
        crate::bridge::task_manager::end_task_manager_process,
        crate::bridge::drop::show_drop_error,
        crate::desktop::builder::sync_view_menu,
    ]);

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/ipc/generated.ts");
    builder
        .export(
            Typescript::default()
                .bigint(BigIntExportBehavior::Number)
                .header(
                    "/* eslint-disable eslint-comments/no-unlimited-disable -- generated file; regenerate with `pnpm gen:ipc` */\n\
                     /* eslint-disable -- generated file; regenerate with `pnpm gen:ipc` */\n\
                     // This file was generated by tauri-specta. Do not edit manually.\n\
                     // Regenerate with: `pnpm gen:ipc` (cargo test bridge::bindings::export_ts_bindings).\n",
                ),
            &path,
        )
        .expect("export TS bindings");

    // tauri-specta 的模板页脚恒定导入 Channel，但当前命令集没有 Channel 参数，
    // 该导入未被使用会触发 tsc 的 noUnusedLocals；仅在全文只出现一次（导入处）时剔除该行，
    // 待有命令真正使用 Channel 时自动保留。
    let generated = std::fs::read_to_string(&path).expect("read generated bindings");
    if generated.matches("TAURI_CHANNEL").count() == 1 {
        let generated = generated.replace("\tChannel as TAURI_CHANNEL,\n", "");
        std::fs::write(&path, generated).expect("write generated bindings");
    }
}
