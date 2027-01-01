//! 面向桌面端 IPC 入口的插件生命周期与快照编排操作。

use crate::AppHandle;
use crate::app_services::ensure_services;
use crate::config;
use crate::service::workflow::instances;

use super::{
    DshPlugin, LocalHmrStatus, PluginRecoveryInfo, acquire_operation_lock, current_preset_hash,
    detect_recovery, disable, enable, errors, install, install_specs, local_plugin_hmr_status,
    local_plugin_hmr_sync, local_spec_from_path, preinstall_pending, remove_many, repo_url_of,
    snapshot, uninstall_recovery, update, update_many, upgrade_recovery, watch,
};

fn mark_preinstall_done(app_handle: &AppHandle) {
    // 预设哈希在锁外读好：update_store_dat_setting 的闭包持有设置写锁，不能再取锁。
    let preset_hash = current_preset_hash(app_handle);
    config::update_store_dat_setting(app_handle, |setting| {
        setting.preinstall_done = true;
        if let Some(hash) = preset_hash {
            setting.preset_hash = Some(hash);
        }
    });
}

pub(crate) async fn install_preinstall(
    ctx: &instances::ProfileCtx,
    app_handle: &AppHandle,
    install_ids: &[String],
    uninstall_ids: &[String],
) -> Result<(), String> {
    crate::service::workflow::escape_inherited_redirection_guard(app_handle)?;
    if !uninstall_ids.is_empty() {
        remove_many(ctx, app_handle, uninstall_ids).await?;
    }
    if !install_ids.is_empty() {
        install(ctx, app_handle, install_ids).await?;
    }
    mark_preinstall_done(app_handle);
    Ok(())
}

pub(crate) fn skip_preinstall(app_handle: &AppHandle) {
    mark_preinstall_done(app_handle);
}

pub(crate) async fn install_specs_and_notify(
    ctx: &instances::ProfileCtx,
    app_handle: &AppHandle,
    specs: &[String],
) -> Result<(), String> {
    crate::service::workflow::escape_inherited_redirection_guard(app_handle)?;
    install_specs(ctx, app_handle, specs).await?;
    watch::force_emit(ctx, app_handle);
    Ok(())
}

pub(crate) fn set_local_plugin_hmr(
    ctx: &instances::ProfileCtx,
    app_handle: &AppHandle,
    enabled: bool,
) -> LocalHmrStatus {
    config::update_store_dat_setting(app_handle, |setting| {
        setting.local_plugin_hmr = enabled;
    });
    let patch = local_plugin_hmr_sync(ctx, app_handle);
    log::info!(
        "[hmr] local plugin hot reload set to {enabled}, layer: {:?}",
        patch.as_ref().map(|path| path.display().to_string())
    );
    local_plugin_hmr_status(ctx, app_handle)
}

pub(crate) async fn get_preinstall_pending(app_handle: AppHandle) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || preinstall_pending(&app_handle))
        .await
        .map_err(|e| format!("PREINSTALL_PENDING_TASK: {e}"))
}

pub(crate) async fn resolve_preinstall_repo_url(
    app_handle: AppHandle,
    id: String,
) -> Result<String, String> {
    let lookup_id = id.clone();
    tauri::async_runtime::spawn_blocking(move || repo_url_of(&app_handle, &lookup_id))
        .await
        .map_err(|e| format!("PREINSTALL_REPO_TASK: {e}"))?
        .ok_or_else(|| format!("PREINSTALL_INVALID_ID: {id}"))
}

pub(crate) async fn list_with_update_cache(
    ctx: instances::ProfileCtx,
    app_handle: AppHandle,
) -> Result<Vec<DshPlugin>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut plugins = watch::list(&ctx, &app_handle);
        update::apply_cache(&ctx, &app_handle, &mut plugins);
        plugins
    })
    .await
    .map_err(|e| format!("PLUGIN_LIST_TASK: {e}"))
}

pub(crate) async fn update_and_notify(
    ctx: &instances::ProfileCtx,
    app_handle: &AppHandle,
    ids: &[String],
) -> Result<(), String> {
    update_many(ctx, app_handle, ids).await?;
    watch::force_emit(ctx, app_handle);
    Ok(())
}

pub(crate) async fn remove_and_notify(
    ctx: &instances::ProfileCtx,
    app_handle: &AppHandle,
    ids: &[String],
) -> Result<(), String> {
    remove_many(ctx, app_handle, ids).await?;
    watch::force_emit(ctx, app_handle);
    Ok(())
}

pub(crate) fn report_error(
    ctx: &instances::ProfileCtx,
    app_handle: &AppHandle,
    id: String,
    error: String,
    action: Option<&str>,
) -> Result<(), String> {
    errors::record(app_handle, &id, action.unwrap_or("runtime"), &error)?;
    watch::force_emit(ctx, app_handle);
    let info = PluginRecoveryInfo {
        plugins: vec![id],
        reason: "runtime".to_string(),
        detail: String::new(),
        raw_error: error,
    };
    ctx.emit_event(app_handle, crate::bridge::events::PluginRecoveryRequired(info));
    Ok(())
}

pub(crate) async fn detect_recovery_blocking(
    ctx: instances::ProfileCtx,
    app_handle: AppHandle,
    logs: Vec<String>,
) -> Result<PluginRecoveryInfo, String> {
    tauri::async_runtime::spawn_blocking(move || detect_recovery(&ctx, &app_handle, &logs))
        .await
        .map_err(|e| format!("PLUGIN_RECOVERY_TASK: {e}"))
}

pub(crate) async fn upgrade_recovery_and_notify(
    ctx: &instances::ProfileCtx,
    app_handle: &AppHandle,
    ids: &[String],
) -> Result<(), String> {
    upgrade_recovery(ctx, app_handle, ids).await?;
    watch::force_emit(ctx, app_handle);
    Ok(())
}

pub(crate) async fn recover_uninstall(
    ctx: instances::ProfileCtx,
    app_handle: AppHandle,
    id: String,
) -> Result<(), String> {
    let mutation =
        crate::service::profile::mutation::acquire(&ensure_services(&app_handle)).await?;
    mutation
        .spawn_blocking(move || {
            uninstall_recovery(&ctx, &app_handle, &id)?;
            watch::force_emit(&ctx, &app_handle);
            Ok(())
        })
        .await
        .map_err(|e| format!("PLUGIN_RECOVERY_TASK: {e}"))?
}

pub(crate) async fn run_plugin_toggle(
    ctx: instances::ProfileCtx,
    action: impl FnOnce(&instances::ProfileCtx) -> Result<(), String> + Send + 'static,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || action(&ctx))
        .await
        .map_err(|error| format!("PLUGIN_TOGGLE_TASK: {error}"))?
}

pub(crate) async fn disable_blocking(
    ctx: instances::ProfileCtx,
    app_handle: AppHandle,
    id: String,
) -> Result<(), String> {
    run_plugin_toggle(ctx, move |ctx| disable(ctx, &app_handle, &id)).await
}

pub(crate) async fn enable_blocking(
    ctx: instances::ProfileCtx,
    app_handle: AppHandle,
    id: String,
) -> Result<(), String> {
    run_plugin_toggle(ctx, move |ctx| enable(ctx, &app_handle, &id)).await
}

pub(crate) async fn snapshot_create_locked(
    ctx: instances::ProfileCtx,
    app_handle: AppHandle,
    id: String,
) -> Result<snapshot::SnapshotInfo, String> {
    let operation = acquire_operation_lock(&ensure_services(&app_handle).plugin).await?;
    tauri::async_runtime::spawn_blocking(move || {
        let _operation = operation;
        snapshot::create(&ctx, &app_handle, &id)
    })
    .await
    .map_err(|e| format!("SNAPSHOT_CREATE_TASK: {e}"))?
}

pub(crate) async fn snapshot_create_many_locked(
    ctx: instances::ProfileCtx,
    app_handle: AppHandle,
    ids: Vec<String>,
) -> Result<Vec<snapshot::SnapshotResult>, String> {
    let operation = acquire_operation_lock(&ensure_services(&app_handle).plugin).await?;
    tauri::async_runtime::spawn_blocking(move || {
        let _operation = operation;
        snapshot::create_many(&ctx, &app_handle, &ids)
    })
    .await
    .map_err(|e| format!("SNAPSHOT_CREATE_TASK: {e}"))
}

pub(crate) async fn snapshot_get_blocking(
    ctx: instances::ProfileCtx,
    app_handle: AppHandle,
    id: String,
) -> snapshot::PluginBackupInfo {
    tauri::async_runtime::spawn_blocking(move || snapshot::get(&ctx, &app_handle, &id))
        .await
        .unwrap_or_else(|e| {
            log::warn!("get_plugin_backup task failed: {e}");
            snapshot::PluginBackupInfo {
                exists: false,
                created: None,
                size: 0,
                include_config: false,
            }
        })
}

pub(crate) async fn snapshot_restore_and_notify(
    ctx: &instances::ProfileCtx,
    app_handle: &AppHandle,
    id: &str,
) -> Result<(), String> {
    snapshot::restore(ctx, app_handle, id).await?;
    watch::force_emit(ctx, app_handle);
    Ok(())
}

pub(crate) async fn snapshot_delete_locked(
    ctx: instances::ProfileCtx,
    app_handle: AppHandle,
    id: String,
) -> Result<(), String> {
    let operation = acquire_operation_lock(&ensure_services(&app_handle).plugin).await?;
    tauri::async_runtime::spawn_blocking(move || {
        let _operation = operation;
        snapshot::delete(&ctx, &app_handle, &id)
    })
    .await
    .map_err(|e| format!("SNAPSHOT_DELETE_TASK: {e}"))?
}

pub(crate) async fn pick_local_plugin_dir(app_handle: AppHandle) -> Result<Option<String>, String> {
    #[cfg(windows)]
    {
        use tauri::Manager;
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let app = app_handle.clone();
        app_handle
            .run_on_main_thread(move || {
                let mut dialog = rfd::FileDialog::new().set_title("选择本地插件目录");
                if let Some(window) = app.get_window(crate::desktop::builder::MAIN_WINDOW_LABEL) {
                    dialog = dialog.set_parent(&window);
                }
                let picked = dialog.pick_folder().map(|dir| local_spec_from_path(&dir));
                let _ = sender.send(picked);
            })
            .map_err(|error| format!("PLUGIN_PICK_FOLDER_FAILED: {error}"))?;
        receiver
            .await
            .map_err(|error| format!("PLUGIN_PICK_FOLDER_FAILED: {error}"))
    }
    #[cfg(not(windows))]
    {
        let _ = app_handle;
        let picked = rfd::AsyncFileDialog::new()
            .set_title("选择本地插件目录")
            .pick_folder()
            .await;
        Ok(picked.map(|handle| local_spec_from_path(handle.path())))
    }
}
