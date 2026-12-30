//! 预装与已安装插件的增删改查、管理。

use crate::bridge::error::IpcError;

#[cfg(test)]
use crate::app_services::AppServices;
use crate::app_services::{PluginServices, ensure_services};
use crate::{AppHandle, Window};
use crate::config;
use crate::service::{plugin, workflow::instances};

use tauri_plugin_opener::OpenerExt;

fn mark_preinstall_done(app_handle: &AppHandle) {
    // 预设哈希在锁外读好：update_store_dat_setting 的闭包持有设置写锁，不能再取锁。
    let preset_hash = plugin::current_preset_hash(app_handle);
    config::update_store_dat_setting(app_handle, |setting| {
        setting.preinstall_done = true;
        if let Some(hash) = preset_hash {
            setting.preset_hash = Some(hash);
        }
    });
}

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
    crate::service::workflow::escape_inherited_redirection_guard(&app_handle)?;
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    if !uninstall_ids.is_empty() {
        plugin::remove_many(&ctx, &app_handle, &uninstall_ids).await?;
    }
    if !install_ids.is_empty() {
        plugin::install(&ctx, &app_handle, &install_ids).await?;
    }
    mark_preinstall_done(&app_handle);
    Ok(())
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
    crate::service::workflow::escape_inherited_redirection_guard(&app_handle)?;
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::install_specs(&ctx, &app_handle, &specs).await?;
    plugin::watch::force_emit(&ctx, &app_handle);
    Ok(())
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
    config::update_store_dat_setting(&app_handle, |setting| {
        setting.local_plugin_hmr = enabled;
    });
    let patch = plugin::local_plugin_hmr_sync(&ctx, &app_handle);
        log::info!(
            "[hmr] local plugin hot reload set to {enabled}, layer: {:?}",
            patch.as_ref().map(|path| path.display().to_string())
        );
    Ok(plugin::local_plugin_hmr_status(&ctx, &app_handle))
}

#[tauri::command]
#[specta::specta]
pub async fn inspect_plugin_specs(
    app_handle: AppHandle,
    _window: Window,
    specs: Vec<String>,
    dsh: Option<String>,
) -> Result<Vec<plugin::compat::PluginInspect>, IpcError> {
    plugin::inspect_specs(&app_handle, &specs, dsh).await.map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn allow_plugin_versions(
    app_handle: AppHandle,
    window: Window,
    versions: Vec<plugin::IncompatibleVersion>,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::allow_version_exemptions(&ctx, &app_handle, &versions).await.map_err(IpcError::from_legacy)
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
    plugin::allow_policy_versions(&ctx, &app_handle, &versions, expected_profile.as_deref()).await.map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn skip_preinstall_plugins(
    app_handle: AppHandle,
    _window: Window,
) -> Result<(), IpcError> {
    mark_preinstall_done(&app_handle);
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
    plugin::ensure_internal_plugins(&ctx, &app_handle).await.map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn cancel_internal_plugins(
    app_handle: AppHandle,
    window: Window,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::cancel_internal_plugins(&app_handle, &ctx).await.map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn get_preinstall_pending(
    app_handle: AppHandle,
    _window: Window,
) -> Result<bool, IpcError> {
    let pending = tauri::async_runtime::spawn_blocking(move || plugin::preinstall_pending(&app_handle))
        .await
        .map_err(|e| IpcError::from(format!("PREINSTALL_PENDING_TASK: {e}")))?;
    Ok(pending)
}

#[tauri::command]
#[specta::specta]
pub async fn open_preinstall_repo(app_handle: AppHandle, id: String) -> Result<(), IpcError> {
    let lookup_app = app_handle.clone();
    let lookup_id = id.clone();
    let url = tauri::async_runtime::spawn_blocking(move || plugin::repo_url_of(&lookup_app, &lookup_id))
        .await
        .map_err(|e| IpcError::from(format!("PREINSTALL_REPO_TASK: {e}")))?
        .ok_or_else(|| format!("PREINSTALL_INVALID_ID: {id}"))?;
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
    tauri::async_runtime::spawn_blocking(move || {
        let mut plugins = plugin::watch::list(&ctx, &app_handle);
        plugin::update::apply_cache(&ctx, &app_handle, &mut plugins);
        plugins
    })
    .await
    .map_err(|e| IpcError::from(format!("PLUGIN_LIST_TASK: {e}")))
}

#[tauri::command]
#[specta::specta]
pub async fn refresh_plugin_updates(
    app_handle: AppHandle,
    window: Window,
) -> Result<Vec<plugin::DshPlugin>, IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::update::refresh(&ctx, &app_handle).await.map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn update_dsh_plugins(
    app_handle: AppHandle,
    window: Window,
    ids: Vec<String>,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::update_many(&ctx, &app_handle, &ids).await?;
    plugin::watch::force_emit(&ctx, &app_handle);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn remove_dsh_plugins(
    app_handle: AppHandle,
    window: Window,
    ids: Vec<String>,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::remove_many(&ctx, &app_handle, &ids).await?;
    plugin::watch::force_emit(&ctx, &app_handle);
    Ok(())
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
    plugin::errors::record(
        &app_handle,
        &id,
        action.as_deref().unwrap_or("runtime"),
        &error,
    )?;
    plugin::watch::force_emit(&ctx, &app_handle);
    let info = plugin::PluginRecoveryInfo {
        plugins: vec![id],
        reason: "runtime".to_string(),
        detail: String::new(),
        raw_error: error,
    };
    ctx.emit_event(&app_handle, crate::bridge::events::PluginRecoveryRequired(info));
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn detect_plugin_recovery(
    app_handle: AppHandle,
    window: Window,
    logs: Vec<String>,
) -> Result<plugin::PluginRecoveryInfo, IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    tauri::async_runtime::spawn_blocking(move || plugin::detect_recovery(&ctx, &app_handle, &logs))
    .await
    .map_err(|e| IpcError::from(format!("PLUGIN_RECOVERY_TASK: {e}")))
}

#[tauri::command]
#[specta::specta]
pub async fn upgrade_recovery_plugins(
    app_handle: AppHandle,
    window: Window,
    ids: Vec<String>,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::upgrade_recovery(&ctx, &app_handle, &ids).await?;
    plugin::watch::force_emit(&ctx, &app_handle);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn recover_plugin(
    app_handle: AppHandle,
    window: Window,
    id: String,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    let mutation = crate::service::profile::mutation::acquire(&ensure_services(&app_handle),
        ).await?;
    mutation.spawn_blocking(move || {
        plugin::uninstall_recovery(&ctx, &app_handle, &id)?;
        plugin::watch::force_emit(&ctx, &app_handle);
        Ok(())
    })
    .await
    .map_err(|e| IpcError::from(format!("PLUGIN_RECOVERY_TASK: {e}")))?
}

#[tauri::command]
#[specta::specta]
pub async fn disable_dsh_plugin(
    app_handle: AppHandle,
    window: Window,
    id: String,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    run_plugin_toggle(ctx, move |ctx| plugin::disable(ctx, &app_handle, &id)).await
}

#[tauri::command]
#[specta::specta]
pub async fn enable_dsh_plugin(
    app_handle: AppHandle,
    window: Window,
    id: String,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    run_plugin_toggle(ctx, move |ctx| plugin::enable(ctx, &app_handle, &id)).await
}

async fn run_plugin_toggle(
    ctx: instances::ProfileCtx,
    action: impl FnOnce(&instances::ProfileCtx) -> Result<(), String> + Send + 'static,
) -> Result<(), IpcError> {
    Ok(tauri::async_runtime::spawn_blocking(move || action(&ctx))
        .await
        .map_err(|error| format!("PLUGIN_TOGGLE_TASK: {error}"))??)
}

#[tauri::command]
#[specta::specta]
pub async fn snapshot_plugin(
    app_handle: AppHandle,
    window: Window,
    id: String,
) -> Result<plugin::snapshot::SnapshotInfo, IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    let operation = plugin::acquire_operation_lock(&ensure_services(&app_handle).plugin).await?;
    tauri::async_runtime::spawn_blocking(move || {
        let _operation = operation;
        plugin::snapshot::create(&ctx, &app_handle, &id)
    })
    .await
    .map_err(|e| IpcError::from(format!("SNAPSHOT_CREATE_TASK: {e}")))?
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
    let operation = plugin::acquire_operation_lock(&ensure_services(&app_handle).plugin).await?;
    tauri::async_runtime::spawn_blocking(move || {
        let _operation = operation;
        plugin::snapshot::create_many(&ctx, &app_handle, &ids)
    })
    .await
    .map_err(|e| IpcError::from(format!("SNAPSHOT_CREATE_TASK: {e}")))
}

#[tauri::command]
#[specta::specta]
pub async fn get_plugin_backup(
    app_handle: AppHandle,
    window: Window,
    id: String,
) -> plugin::snapshot::PluginBackupInfo {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    tauri::async_runtime::spawn_blocking(move || plugin::snapshot::get(&ctx, &app_handle, &id))
        .await
        .unwrap_or_else(|e| {
            log::warn!("get_plugin_backup task failed: {e}");
            plugin::snapshot::PluginBackupInfo {
                exists: false,
                created: None,
                size: 0,
                include_config: false,
            }
        })
}

#[tauri::command]
#[specta::specta]
pub async fn restore_plugin(
    app_handle: AppHandle,
    window: Window,
    id: String,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    plugin::snapshot::restore(&ctx, &app_handle, &id).await?;
    plugin::watch::force_emit(&ctx, &app_handle);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn pick_local_plugin_dir(app_handle: AppHandle) -> Result<Option<String>, IpcError> {
    #[cfg(windows)]
    {
        use tauri::Manager;
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let app = app_handle.clone();
        app_handle
            .run_on_main_thread(move || {
                let mut dialog = rfd::FileDialog::new().set_title("选择本地插件目录");
                if let Some(window) =
                    app.get_window(crate::desktop::builder::MAIN_WINDOW_LABEL)
                {
                    dialog = dialog.set_parent(&window);
                }
                let picked = dialog
                    .pick_folder()
                    .map(|dir| plugin::local_spec_from_path(&dir));
                let _ = sender.send(picked);
            })
            .map_err(|error| format!("PLUGIN_PICK_FOLDER_FAILED: {error}"))?;
        receiver
            .await
            .map_err(|error| IpcError::from(format!("PLUGIN_PICK_FOLDER_FAILED: {error}")))
    }
    #[cfg(not(windows))]
    {
        let _ = app_handle;
        let picked = rfd::AsyncFileDialog::new()
            .set_title("选择本地插件目录")
            .pick_folder()
            .await;
        Ok(picked.map(|handle| plugin::local_spec_from_path(handle.path())))
    }
}

#[tauri::command]
#[specta::specta]
pub async fn delete_plugin_backup(
    app_handle: AppHandle,
    window: Window,
    id: String,
) -> Result<(), IpcError> {
    let ctx = instances::ProfileCtx::for_window(&app_handle, window.label());
    let operation = plugin::acquire_operation_lock(&ensure_services(&app_handle).plugin).await?;
    tauri::async_runtime::spawn_blocking(move || {
        let _operation = operation;
        plugin::snapshot::delete(&ctx, &app_handle, &id)
    })
    .await
    .map_err(|e| format!("SNAPSHOT_DELETE_TASK: {e}"))?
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
        let operation = plugin::acquire_operation_lock(&app_services.plugin).await.unwrap();
        let dispatch_thread = std::thread::current().id();
        let root = scratch.path().to_path_buf();
        let (entered, started) = tokio::sync::oneshot::channel();
        let mut toggle = Box::pin(run_plugin_toggle(
            instances::ProfileCtx::for_profile("profile-a"),
            move |ctx| {
                assert_ne!(std::thread::current().id(), dispatch_thread);
                entered.send(()).unwrap();
                let _operation =
                    tauri::async_runtime::block_on(plugin::acquire_operation_lock(&
                        app_services.plugin))?;
                assert_eq!(ctx.profile(), "profile-a");
                plugin::disable::disable_plugin_at(&root.join(ctx.profile()), "dsh-better-sidebar")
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
