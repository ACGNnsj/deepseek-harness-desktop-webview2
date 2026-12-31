//! Core Provisioning 的生产 Tauri adapter：把 `AppHandle`、`ProfileCtx`、
//! 磁盘/配置读取与远端下载实现接到 `ProvisioningHost` seam 上。

use crate::AppHandle;
use crate::app_services::ensure_services;
use crate::config;
use crate::service::cli;
use crate::service::core;
use crate::service::download::{self, Installable, npm};
use crate::service::workflow::{
    self, InstallFailure,
    instances::ProfileCtx,
    status::Status,
};

use super::{
    CoreInstallPlan, CoreTransitionAction, DeliveryMode, LocalStateSnapshot, ProvisioningHost,
};

pub struct TauriProvisioningHost<'a> {
    app_handle: &'a AppHandle,
    ctx: Option<&'a ProfileCtx>,
}

impl<'a> TauriProvisioningHost<'a> {
    pub fn for_app(app_handle: &'a AppHandle) -> Self {
        Self {
            app_handle,
            ctx: None,
        }
    }

    pub fn for_profile(app_handle: &'a AppHandle, ctx: &'a ProfileCtx) -> Self {
        Self {
            app_handle,
            ctx: Some(ctx),
        }
    }
}

fn active_dsh_version(app_handle: &AppHandle) -> Option<String> {
    core::active_version(app_handle).or_else(|| config::get_dsh_version(app_handle))
}

fn active_is_preview_core(app_handle: &AppHandle, core_asar: bool) -> bool {
    if core::active_source(app_handle) != core::CoreSource::App {
        return false;
    }
    if core_asar {
        config::get_dsh_pkg_tag(app_handle)
            .as_deref()
            .is_some_and(download::is_preview_tag)
    } else {
        active_dsh_version(app_handle)
            .as_deref()
            .is_some_and(npm::is_preview_version)
    }
}

fn capture_local_state(app_handle: &AppHandle) -> LocalStateSnapshot {
    let dsh_files_ok = download::Dsh.check_installed(app_handle);
    let npm_ok = download::Npm.check_installed(app_handle);
    let pnpm_ok = download::Pnpm.check_installed(app_handle);
    let git_ok = config::git_runtime_ready(app_handle);
    let setting = config::get_store_dat_setting(app_handle);
    let delivery_mode = if setting.core_asar {
        DeliveryMode::CoreAsar
    } else if core::directory_core_uses_pkg() {
        DeliveryMode::PkgDirectory
    } else {
        DeliveryMode::NpmDirectory
    };
    let installed_version = dsh_files_ok
        .then(|| core::installed_core_version(app_handle))
        .flatten();
    let managed_version = dsh_files_ok
        .then(|| {
            core::app_core_version(
                &ensure_services(app_handle).caches,
                &config::get_dsh_install_path(app_handle),
                config::get_dsh_pkg_tag(app_handle).as_deref(),
            )
            .or_else(|| config::get_dsh_version(app_handle))
        })
        .flatten();
    let active_slot_is_managed_npm = core::active_is_managed_npm_directory(app_handle);
    let active_slot_is_pkg_ready = active_slot_is_managed_npm
        && core::is_pkg_directory_slot(&config::dependencies::active_root(
            app_handle,
            config::dependencies::DEP_DSH,
        ));

    LocalStateSnapshot {
        dsh_files_ok,
        npm_ok,
        pnpm_ok,
        git_ok,
        store_installed: setting.installed,
        delivery_mode,
        format_pending: core::format_pending(app_handle),
        local_active: core::active_source(app_handle) == core::CoreSource::Local,
        preview_active: active_is_preview_core(app_handle, setting.core_asar),
        active_version: active_dsh_version(app_handle),
        installed_version,
        managed_version,
        record_commit: config::get_dsh_pkg_commit(app_handle),
        record_tag: config::get_dsh_pkg_tag(app_handle),
        active_slot_is_managed_npm,
        active_slot_is_pkg_ready,
    }
}

impl ProvisioningHost for TauriProvisioningHost<'_> {
    type InstallGuard<'a>
        = tokio::sync::MutexGuard<'a, ()>
    where
        Self: 'a;

    fn escape_inherited_redirection_guard(&self) -> Result<(), String> {
        workflow::escape_inherited_redirection_guard(self.app_handle)
    }

    fn try_lock_install(&self) -> Option<Self::InstallGuard<'_>> {
        let services = ensure_services(self.app_handle);
        // `services` is a `tauri::State<'_, AppServices>` whose reference lives as long as
        // `self.app_handle`, so `inner()` preserves the borrow lifetime cleanly.
        services.inner().desktop.install_lock.try_lock().ok()
    }

    async fn recover_interrupted_pkg_commits(&self) {
        core::recover_interrupted_pkg_commits(self.app_handle).await;
    }

    async fn inspect_local_state(&self) -> Result<LocalStateSnapshot, String> {
        let app_clone = self.app_handle.clone();
        tauri::async_runtime::spawn_blocking(move || capture_local_state(&app_clone))
            .await
            .map_err(|e| e.to_string())
    }

    async fn fetch_latest_pkg(&self) -> Result<download::LatestDshPkg, String> {
        download::fetch_latest_dsh_pkg_info(self.app_handle).await
    }

    async fn fetch_pkg_tags(&self) -> Result<Vec<(String, String)>, String> {
        download::fetch_dsh_pkg_tags(self.app_handle).await
    }

    async fn pkg_release_tag_for_version(&self, version: &str) -> Result<Option<String>, String> {
        core::pkg_release_tag_for_version(self.app_handle, version).await
    }

    async fn fetch_latest_npm(&self) -> Result<Option<String>, String> {
        npm::fetch_latest(self.app_handle).await
    }

    fn try_with_core_transition(&self, action: CoreTransitionAction) -> bool {
        let Ok(_transition) =
            workflow::try_acquire_core_transition(&ensure_services(self.app_handle).workflow)
        else {
            return false;
        };
        match action {
            CoreTransitionAction::RecordMappings => {
                download::record_mappings(self.app_handle);
            }
            CoreTransitionAction::HealInstalledAndSyncCli => {
                config::update_store_dat_setting(self.app_handle, |setting| {
                    setting.installed = true;
                });
                if let Err(e) = cli::sync_from_settings(self.app_handle) {
                    log::warn!("cli link sync failed: {e}");
                }
            }
            CoreTransitionAction::SyncCliLink => {
                if let Err(e) = cli::sync_from_settings(self.app_handle) {
                    log::warn!("cli link sync failed: {e}");
                }
            }
        }
        true
    }

    fn heal_pkg_identity(&self, commit: String, tag: String) {
        config::set_dsh_pkg_identity(self.app_handle, commit, tag);
    }

    fn mark_store_installed(&self) {
        config::update_store_dat_setting(self.app_handle, |setting| setting.installed = true);
    }

    fn set_and_emit_status(&self, status: Status) {
        if let Some(ctx) = self.ctx {
            workflow::status::set_status(ctx, status);
            workflow::status::emit_status(ctx, self.app_handle);
        }
    }

    async fn execute_install(&self, plan: CoreInstallPlan) -> Result<bool, InstallFailure> {
        let ctx = self
            .ctx
            .ok_or_else(|| InstallFailure::from("PROFILE_CTX_MISSING: install requires window profile".to_string()))?;
        workflow::install(ctx, self.app_handle, plan).await
    }
}
