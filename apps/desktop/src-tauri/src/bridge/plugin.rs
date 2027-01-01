//! 预装与已安装插件的增删改查、管理。

use crate::bridge::error::IpcError;

#[cfg(test)]
use crate::app_services::AppServices;
use crate::service::{plugin, workflow::instances};
use crate::{AppHandle, Window};

use tauri_plugin_opener::OpenerExt;

#[tauri::command]
#[specta::specta]
pub async fn get_preinstall_plugins(
    app_handle: AppHandle,
    window: Window,
) -> Result<Vec<plugin::PreinstallPlugin>, IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    Ok(plugin::list(&ctx, &app_handle))
}

#[tauri::command]
#[specta::specta]
pub async fn install_preinstall_plugins(
    app_handle: AppHandle,
    window: Window,
    install_ids: Vec<String>,
    uninstall_ids: Vec<String>,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::actions::install_preinstall(&ctx, &app_handle, &install_ids, &uninstall_ids)
        .await
        .map_err(IpcError::from)
}

#[tauri::command]
#[specta::specta]
pub async fn cancel_plugin_processes(app_handle: AppHandle) {
    plugin::cancel(&app_handle).await;
}

#[tauri::command]
#[specta::specta]
pub async fn install_plugin_specs(
    app_handle: AppHandle,
    window: Window,
    specs: Vec<String>,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::actions::install_specs_and_notify(&ctx, &app_handle, &specs)
        .await
        .map_err(IpcError::from)
}

#[tauri::command]
#[specta::specta]
pub async fn get_local_plugin_hmr(
    app_handle: AppHandle,
    window: Window,
) -> Result<plugin::LocalHmrStatus, IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    Ok(plugin::local_plugin_hmr_status(&ctx, &app_handle))
}

#[tauri::command]
#[specta::specta]
pub async fn set_local_plugin_hmr(
    app_handle: AppHandle,
    window: Window,
    enabled: bool,
) -> Result<plugin::LocalHmrStatus, IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    Ok(plugin::actions::set_local_plugin_hmr(&ctx, &app_handle, enabled))
}

#[tauri::command]
#[specta::specta]
pub async fn inspect_plugin_specs(
    app_handle: AppHandle,
    _window: Window,
    specs: Vec<String>,
    dsh: Option<String>,
) -> Result<Vec<plugin::compat::PluginInspect>, IpcError> {
    plugin::inspect_specs(&app_handle, &specs, dsh)
        .await
        .map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn allow_plugin_versions(
    app_handle: AppHandle,
    window: Window,
    versions: Vec<plugin::IncompatibleVersion>,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::allow_version_exemptions(&ctx, &app_handle, &versions)
        .await
        .map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn allow_plugin_policy_versions(
    app_handle: AppHandle,
    window: Window,
    versions: Vec<plugin::PolicyBlockedVersion>,
    expected_profile: Option<String>,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::allow_policy_versions(&ctx, &app_handle, &versions, expected_profile.as_deref())
        .await
        .map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn skip_preinstall_plugins(
    app_handle: AppHandle,
    _window: Window,
) -> Result<(), IpcError> {
    plugin::actions::skip_preinstall(&app_handle);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn ensure_internal_plugins(
    app_handle: AppHandle,
    window: Window,
) -> Result<(), IpcError> {
    crate::service::workflow::escape_inherited_redirection_guard(&app_handle)?;
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::ensure_internal_plugins(&ctx, &app_handle)
        .await
        .map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn cancel_internal_plugins(
    app_handle: AppHandle,
    window: Window,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::cancel_internal_plugins(&app_handle, &ctx)
        .await
        .map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn get_preinstall_pending(
    app_handle: AppHandle,
    _window: Window,
) -> Result<bool, IpcError> {
    plugin::actions::get_preinstall_pending(app_handle)
        .await
        .map_err(IpcError::from)
}

#[tauri::command]
#[specta::specta]
pub async fn open_preinstall_repo(app_handle: AppHandle, id: String) -> Result<(), IpcError> {
    let url = plugin::actions::resolve_preinstall_repo_url(app_handle.clone(), id).await?;
    app_handle
        .opener()
        .open_url(url, None::<&str>)
        .map_err(|e| IpcError::from(e.to_string()))
}

#[tauri::command]
#[specta::specta]
pub async fn get_dsh_plugins(
    app_handle: AppHandle,
    window: Window,
) -> Result<Vec<plugin::DshPlugin>, IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::actions::list_with_update_cache(ctx, app_handle)
        .await
        .map_err(IpcError::from)
}

#[tauri::command]
#[specta::specta]
pub async fn refresh_plugin_updates(
    app_handle: AppHandle,
    window: Window,
) -> Result<Vec<plugin::DshPlugin>, IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::update::refresh(&ctx, &app_handle)
        .await
        .map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn update_dsh_plugins(
    app_handle: AppHandle,
    window: Window,
    ids: Vec<String>,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::actions::update_and_notify(&ctx, &app_handle, &ids)
        .await
        .map_err(IpcError::from)
}

#[tauri::command]
#[specta::specta]
pub async fn remove_dsh_plugins(
    app_handle: AppHandle,
    window: Window,
    ids: Vec<String>,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::actions::remove_and_notify(&ctx, &app_handle, &ids)
        .await
        .map_err(IpcError::from)
}

#[tauri::command]
#[specta::specta]
pub fn report_plugin_error(
    app_handle: AppHandle,
    window: Window,
    id: String,
    error: String,
    action: Option<String>,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::actions::report_error(&ctx, &app_handle, id, error, action.as_deref())
        .map_err(IpcError::from)
}

#[tauri::command]
#[specta::specta]
pub async fn detect_plugin_recovery(
    app_handle: AppHandle,
    window: Window,
    logs: Vec<String>,
) -> Result<plugin::PluginRecoveryInfo, IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::actions::detect_recovery_blocking(ctx, app_handle, logs)
        .await
        .map_err(IpcError::from)
}

#[tauri::command]
#[specta::specta]
pub async fn upgrade_recovery_plugins(
    app_handle: AppHandle,
    window: Window,
    ids: Vec<String>,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::actions::upgrade_recovery_and_notify(&ctx, &app_handle, &ids)
        .await
        .map_err(IpcError::from)
}

#[tauri::command]
#[specta::specta]
pub async fn recover_plugin(
    app_handle: AppHandle,
    window: Window,
    id: String,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::actions::recover_uninstall(ctx, app_handle, id)
        .await
        .map_err(IpcError::from)
}

#[tauri::command]
#[specta::specta]
pub async fn disable_dsh_plugin(
    app_handle: AppHandle,
    window: Window,
    id: String,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::actions::disable_blocking(ctx, app_handle, id)
        .await
        .map_err(IpcError::from)
}

#[tauri::command]
#[specta::specta]
pub async fn enable_dsh_plugin(
    app_handle: AppHandle,
    window: Window,
    id: String,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::actions::enable_blocking(ctx, app_handle, id)
        .await
        .map_err(IpcError::from)
}

#[tauri::command]
#[specta::specta]
pub async fn snapshot_plugin(
    app_handle: AppHandle,
    window: Window,
    id: String,
) -> Result<plugin::snapshot::SnapshotInfo, IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::actions::snapshot_create_locked(ctx, app_handle, id)
        .await
        .map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn snapshot_plugins(
    app_handle: AppHandle,
    window: Window,
    ids: Vec<String>,
) -> Result<Vec<plugin::snapshot::SnapshotResult>, IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::actions::snapshot_create_many_locked(ctx, app_handle, ids)
        .await
        .map_err(IpcError::from)
}

#[tauri::command]
#[specta::specta]
pub async fn get_plugin_backup(
    app_handle: AppHandle,
    window: Window,
    id: String,
) -> plugin::snapshot::PluginBackupInfo {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::actions::snapshot_get_blocking(ctx, app_handle, id).await
}

#[tauri::command]
#[specta::specta]
pub async fn restore_plugin(
    app_handle: AppHandle,
    window: Window,
    id: String,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::actions::snapshot_restore_and_notify(&ctx, &app_handle, &id)
        .await
        .map_err(IpcError::from)
}

#[tauri::command]
#[specta::specta]
pub async fn pick_local_plugin_dir(app_handle: AppHandle) -> Result<Option<String>, IpcError> {
    plugin::actions::pick_local_plugin_dir(app_handle)
        .await
        .map_err(IpcError::from)
}

#[tauri::command]
#[specta::specta]
pub async fn delete_plugin_backup(
    app_handle: AppHandle,
    window: Window,
    id: String,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::actions::snapshot_delete_locked(ctx, app_handle, id)
        .await
        .map_err(IpcError::from_legacy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test(flavor = "current_thread")]
    async fn plugin_toggle_waits_off_dispatch_thread_with_captured_profile() {
        let app_services = AppServices::default();
        let _test_guard = plugin::TEST_PROCESS_LOCK.lock().await;
        let scratch = tempfile::tempdir().unwrap();
        let first = scratch.path().join("profile-a");
        let second = scratch.path().join("profile-b");
        for profile in [&first, &second] {
            std::fs::create_dir(profile).unwrap();
            std::fs::write(
                profile.join("package.json"),
                r#"{"dependencies":{"dsh-better-sidebar":"1.0.0"}}"#,
            )
            .unwrap();
        }
        let operation = plugin::acquire_operation_lock(&app_services.plugin)
            .await
            .unwrap();
        let dispatch_thread = std::thread::current().id();
        let root = scratch.path().to_path_buf();
        let (entered, started) = tokio::sync::oneshot::channel();
        let mut toggle = Box::pin(plugin::actions::run_plugin_toggle(
            instances::ProfileCtx::for_profile("profile-a"),
            move |ctx| {
                assert_ne!(std::thread::current().id(), dispatch_thread);
                entered.send(()).unwrap();
                let _operation = tauri::async_runtime::block_on(plugin::acquire_operation_lock(
                    &app_services.plugin,
                ))?;
                assert_eq!(ctx.profile(), "profile-a");
                plugin::disable::disable_plugin_at(
                    &root.join(ctx.profile()),
                    "dsh-better-sidebar",
                )
            },
        ));
        assert!(
            tokio::time::timeout(Duration::from_millis(30), &mut toggle)
                .await
                .is_err()
        );
        tokio::time::timeout(Duration::from_secs(5), started)
            .await
            .unwrap()
            .unwrap();
        assert!(!first.join("cordis.patch.yml").exists());
        assert!(!second.join("cordis.patch.yml").exists());
        drop(operation);
        tokio::time::timeout(Duration::from_secs(5), toggle)
            .await
            .unwrap()
            .unwrap();
        assert!(plugin::disable::has_patch_disable(
            &first,
            "dsh-better-sidebar"
        ));
        assert!(!second.join("cordis.patch.yml").exists());
    }
}
