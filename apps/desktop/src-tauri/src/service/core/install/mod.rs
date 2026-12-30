use crate::app_services::{ensure_services};
use crate::AppHandle;
use crate::config;
use crate::service::download::{self, npm};
use crate::service::workflow;
use async_trait::async_trait;
use std::path::Path;
use std::process::Stdio;
use tokio::sync::OwnedMutexGuard;
use tokio::process::Command;

const ALLOW_BUILDS: &str = "packages:\n  - '.'\nallowBuilds:\n  '@deepseek-ai/dsh-subprocess-local': true\n  koffi: true\n  node-pty: true\n  protobufjs: false\n";
pub(crate) const PKG_DIRECTORY_MARKER: &str = ".dsh-pkg-directory.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DirectoryCoreDelivery {
    PnpmRegistry,
    PkgRelease,
}

/// 调用方是否已持有共享核心转换锁并停掉活动服务。
pub(crate) enum PkgInstallSite<'a> {
    CallerSerialized,
    Standalone(&'a workflow::instances::ProfileCtx),
}

pub(crate) enum PkgCommitProtection<'a, R: tauri::Runtime> {
    CallerSerialized,
    Standalone(&'a dyn PkgSlotService<R>),
}

#[async_trait]
pub(crate) trait PkgSlotService<R: tauri::Runtime>: Send + Sync {
    async fn acquire_core_transition(&self) -> Result<OwnedMutexGuard<()>, String>;
    fn require_exclusive_profile(&self) -> Result<(), String>;
    fn has_owned_process(&self) -> bool;
    async fn stop(&self, app: AppHandle<R>) -> Result<(), String>;
    async fn terminate_stale(&self, app: AppHandle<R>) -> Result<(), String>;
    async fn start(&self, app: AppHandle<R>) -> Result<(), String>;
}

pub(crate) struct SystemPkgSlotService<'a> {
    app: AppHandle,
    ctx: &'a workflow::instances::ProfileCtx,
}

#[async_trait]
impl PkgSlotService<tauri::Wry> for SystemPkgSlotService<'_> {
    async fn acquire_core_transition(&self) -> Result<OwnedMutexGuard<()>, String> {
        workflow::acquire_core_transition(&ensure_services(&self.app).workflow).await
    }

    fn require_exclusive_profile(&self) -> Result<(), String> {
        self.ctx.require_exclusive()
    }

    fn has_owned_process(&self) -> bool {
        workflow::has_owned_process(self.ctx)
    }

    async fn stop(&self, app: AppHandle) -> Result<(), String> {
        workflow::stop(self.ctx, app).await
    }

    async fn terminate_stale(&self, app: AppHandle) -> Result<(), String> {
        let handle = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            workflow::terminate_stale_harness_processes(&handle)
        })
        .await
        .map_err(|error| format!("CORE_INSTALL_STOP_FAILED: {error}"))?
    }

    async fn start(&self, app: AppHandle) -> Result<(), String> {
        workflow::start(self.ctx, app).await
    }
}

#[async_trait]
pub(crate) trait PkgPayloadValidator<R: tauri::Runtime>: Send + Sync {
    async fn validate_runnable(
        &self,
        app: &AppHandle<R>,
        entry: &Path,
        version: &str,
    ) -> Result<(), String>;
}

pub(crate) struct SystemPkgPayloadValidator;

#[async_trait]
impl PkgPayloadValidator<tauri::Wry> for SystemPkgPayloadValidator {
    async fn validate_runnable(
        &self,
        app: &AppHandle<tauri::Wry>,
        entry: &Path,
        version: &str,
    ) -> Result<(), String> {
        let mut command = tokio::process::Command::from(workflow::node_command(app)?);
        command
            .arg(entry)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let output = tokio::time::timeout(std::time::Duration::from_secs(20), command.output())
            .await
            .map_err(|_| {
                format!("CORE_PAYLOAD_PROBE_TIMEOUT: dsh {version} --version did not finish")
            })?
            .map_err(|error| format!("CORE_PAYLOAD_PROBE_FAILED: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "CORE_PAYLOAD_UNRUNNABLE: dsh {version} --version failed: {}",
                output_tail(&output.stdout, &output.stderr)
            ));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        if !stdout.lines().any(|line| line.trim() == version) {
            return Err(format!(
                "CORE_PAYLOAD_VERSION_UNVERIFIED: expected dsh {version} from --version, got {}",
                stdout.trim()
            ));
        }
        Ok(())
    }
}

pub(crate) fn directory_core_delivery_for_os(os: &str) -> DirectoryCoreDelivery {
    if os == "linux" {
        DirectoryCoreDelivery::PkgRelease
    } else {
        DirectoryCoreDelivery::PnpmRegistry
    }
}

pub(crate) fn directory_core_delivery() -> DirectoryCoreDelivery {
    directory_core_delivery_for_os(std::env::consts::OS)
}

pub(crate) fn directory_core_uses_pkg() -> bool {
    directory_core_delivery() == DirectoryCoreDelivery::PkgRelease
}

pub(crate) fn directory_slot_ready(dir: &Path, delivery: DirectoryCoreDelivery) -> bool {
    delivery != DirectoryCoreDelivery::PkgRelease || is_pkg_directory_slot(dir)
}

pub(crate) fn is_pkg_directory_slot(dir: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(dir.join(PKG_DIRECTORY_MARKER)) else {
        return false;
    };
    let Ok(marker) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    let Some(tag) = marker.get("tag").and_then(|value| value.as_str()) else {
        return false;
    };
    let Some(version) = download::parse_version_from_tag(tag) else {
        return false;
    };
    config::dsh_version_at(&config::asar::CatalogCache::default(), &config::manifest_in(dir)).as_deref() == Some(version.as_str())
}

pub(crate) fn release_tag_for_version(
    metas: &[download::DshPkgReleaseMeta],
    version: &str,
) -> Option<String> {
    metas
        .iter()
        .find(|meta| {
            download::parse_version_from_tag(&meta.tag).as_deref() == Some(version)
        })
        .map(|meta| meta.tag.clone())
}

pub(crate) fn directory_versions_from_releases(
    metas: &[download::DshPkgReleaseMeta],
) -> Vec<String> {
    download::npm::sorted_versions(
        metas
            .iter()
            .filter_map(|meta| download::parse_version_from_tag(&meta.tag)),
    )
}

pub(crate) async fn pkg_release_tag_for_version(
    app: &AppHandle,
    version: &str,
) -> Result<Option<String>, String> {
    let metas = download::fetch_dsh_pkg_releases(app)
        .await
        .map_err(|error| format!("CORE_RELEASE_CATALOG_FAILED: {error}"))?;
    Ok(release_tag_for_version(&metas, version))
}

pub(crate) fn active_is_managed_npm_directory<R: tauri::Runtime>(app: &AppHandle<R>) -> bool {
    crate::service::core::active_source(app) == crate::service::core::CoreSource::App
        && crate::service::core::running_npm_root(app)
}


pub fn format_pending(app: &AppHandle) -> bool {
    config::dependencies::bundled_core_dir(app).is_none()
        && config::core_entry_exists(&ensure_services(app).caches.catalogs,
            &config::get_dsh_binary_path(app))
        && crate::service::core::app_core_meets_baseline(app)
        && (config::core_archive_in(&config::get_dsh_install_path(app)).is_some()
            != config::get_store_dat_setting(app).core_asar)
}

pub fn install_dir(app: &AppHandle, core_asar: bool, version: &str) -> std::path::PathBuf {
    if core_asar {
        let active = config::get_dsh_install_path(app);
        let deps = config::dependencies::deps_root(app);
        if active.starts_with(&deps) {
            active
        } else {
            deps.join("dsh")
        }
    } else {
        config::dependencies::npm_deps_root(app).join(version)
    }
}


mod npm;
mod pkg;
#[cfg(test)]
mod tests;

pub use npm::{install_into, resolve_target};
pub(crate) use npm::install_into_with_registry;
use npm::*;
pub(crate) use pkg::{publish_pkg_directory_payload, recover_interrupted_pkg_commits};
use pkg::*;
