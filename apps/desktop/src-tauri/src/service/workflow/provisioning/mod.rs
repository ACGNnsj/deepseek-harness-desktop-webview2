//! Core Provisioning 深层模块：统一编排 Harness Core 与 Auxiliary Dependency 的
//! 就绪判定、更新检查、Record Healing、Directory Repair 与安装触发。

mod tauri_adapter;
#[cfg(test)]
mod tests;

use std::cmp::Ordering;
use std::future::Future;

use crate::service::download::{self, npm};
use crate::service::workflow::{InstallFailure, status::Status};

pub use tauri_adapter::TauriProvisioningHost;

/// Harness Core 的分发与落盘形态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryMode {
    CoreAsar,
    PkgDirectory,
    NpmDirectory,
}

/// 传给底层 `workflow::install` 的显式安装计划，消除执行层的重复过期判定。
#[derive(Debug, Clone)]
pub enum CoreInstallPlan {
    /// 仅补装缺失的 Auxiliary Dependency（npm / pnpm / Git），跳过 Harness Core。
    AuxiliaryOnly,
    /// 按 CoreAsar 形态安装/更新 Harness Core（首次安装且元数据拉取失败时为 `None`，由执行层重试）。
    CoreAsar(Option<download::LatestDshPkg>),
    /// 按目录形态（PkgDirectory 或 NpmDirectory）安装/修复/更新 Harness Core。
    DirectoryCore(Option<String>),
}

/// 本地盘面与配置的一次性只读快照，保证 `runtime_ready`、`check_dsh_update`、
/// `pkg_directory_repair_pending` 与 `install_dependencies` 共享同一套事实口径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalStateSnapshot {
    pub dsh_files_ok: bool,
    pub npm_ok: bool,
    pub pnpm_ok: bool,
    pub git_ok: bool,
    pub store_installed: bool,
    pub delivery_mode: DeliveryMode,
    pub format_pending: bool,
    pub local_active: bool,
    pub preview_active: bool,
    pub active_version: Option<String>,
    pub installed_version: Option<String>,
    pub managed_version: Option<String>,
    pub record_commit: Option<String>,
    pub record_tag: Option<String>,
    pub active_slot_is_managed_npm: bool,
    pub active_slot_is_pkg_ready: bool,
}

impl LocalStateSnapshot {
    pub fn all_runtime_files_ready(&self) -> bool {
        self.dsh_files_ok && self.npm_ok && self.pnpm_ok && self.git_ok
    }

    fn update_check_uses_pkg(&self) -> bool {
        matches!(
            self.delivery_mode,
            DeliveryMode::CoreAsar | DeliveryMode::PkgDirectory
        )
    }
}

/// 需要在 `core_transition` 互斥锁下执行的幂等收尾动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreTransitionAction {
    RecordMappings,
    HealInstalledAndSyncCli,
    SyncCliLink,
}

/// Core Provisioning 的底部 seam：生产环境由 `TauriProvisioningHost` 适配，
/// 测试环境由内存 fake adapter 适配。
pub trait ProvisioningHost: Sync {
    type InstallGuard<'a>: Send
    where
        Self: 'a;

    fn escape_inherited_redirection_guard(&self) -> Result<(), String>;
    fn try_lock_install(&self) -> Option<Self::InstallGuard<'_>>;
    fn recover_interrupted_pkg_commits(&self) -> impl Future<Output = ()> + Send;
    fn inspect_local_state(&self) -> impl Future<Output = Result<LocalStateSnapshot, String>> + Send;

    fn fetch_latest_pkg(&self) -> impl Future<Output = Result<download::LatestDshPkg, String>> + Send;
    fn fetch_pkg_tags(
        &self,
    ) -> impl Future<Output = Result<Vec<(String, String)>, String>> + Send;
    fn pkg_release_tag_for_version(
        &self,
        version: &str,
    ) -> impl Future<Output = Result<Option<String>, String>> + Send;
    fn fetch_latest_npm(&self) -> impl Future<Output = Result<Option<String>, String>> + Send;

    fn try_with_core_transition(&self, action: CoreTransitionAction) -> bool;
    fn heal_pkg_identity(&self, commit: String, tag: String);
    fn mark_store_installed(&self);
    fn set_and_emit_status(&self, status: Status);
    fn execute_install(
        &self,
        plan: CoreInstallPlan,
    ) -> impl Future<Output = Result<bool, InstallFailure>> + Send;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpdatePrompt {
    PreviewActive,
    NotNewer,
    Available,
}

fn version_order(candidate: Option<&str>, baseline: Option<&str>) -> Option<Ordering> {
    let candidate = semver::Version::parse(candidate?).ok()?;
    let baseline = semver::Version::parse(baseline?).ok()?;
    Some(candidate.cmp(&baseline))
}

fn is_update_suppressed(latest_version: Option<&str>, active_version: Option<&str>) -> bool {
    matches!(
        version_order(latest_version, active_version),
        Some(Ordering::Less | Ordering::Equal)
    )
}

fn update_prompt(preview_active: bool, latest: Option<&str>, active: Option<&str>) -> UpdatePrompt {
    if preview_active {
        return UpdatePrompt::PreviewActive;
    }
    if is_update_suppressed(latest, active) {
        UpdatePrompt::NotNewer
    } else {
        UpdatePrompt::Available
    }
}

fn preserve_installed_version(
    installed_version: Option<&str>,
    managed_version: Option<&str>,
    latest_version: Option<&str>,
) -> Option<String> {
    let latest = latest_version?;
    for candidate in [installed_version, managed_version] {
        if version_order(candidate, Some(latest)) == Some(Ordering::Greater) {
            return candidate.map(str::to_string);
        }
    }
    None
}

fn resolve_installed_update(
    local_active: bool,
    record_commit: Option<&str>,
    record_tag: Option<&str>,
    installed_version: Option<&str>,
    latest: &download::LatestDshPkg,
    legacy_tags: &[(String, String)],
) -> download::UpdateCheck {
    if local_active {
        download::resolve_update(None, None, installed_version, latest, &[])
    } else {
        download::resolve_update(
            record_commit,
            record_tag,
            installed_version,
            latest,
            legacy_tags,
        )
    }
}

fn can_defer_pkg_repair_failure(optional_pkg_repair: bool, failure: &InstallFailure) -> bool {
    optional_pkg_repair
        && !failure.committed
        && failure.previous_core_runnable
        && (!failure.service_was_running || failure.service_restored)
}

struct PkgDirectoryPlan {
    target_version: Option<String>,
    need_install: bool,
    high_version: Option<String>,
}

fn compute_pkg_directory_target(
    state: &LocalStateSnapshot,
    latest_version: Option<&str>,
    latest_fetched: bool,
    installed_version_has_pkg_release: bool,
) -> (Option<String>, bool) {
    let latest = latest_version.filter(|_| latest_fetched);
    if !state.dsh_files_ok {
        let Some(latest) = latest else {
            return match state.managed_version.as_deref() {
                Some(managed) if installed_version_has_pkg_release => {
                    (Some(managed.to_string()), true)
                }
                _ => (None, true),
            };
        };
        if let Some(newer) = preserve_installed_version(
            state.installed_version.as_deref(),
            state.managed_version.as_deref(),
            Some(latest),
        ) {
            return if installed_version_has_pkg_release {
                (Some(newer), true)
            } else {
                (None, true)
            };
        }
        return (Some(latest.to_string()), true);
    }
    let Some(latest) = latest else {
        return (None, !state.dsh_files_ok);
    };
    if let Some(newer) = preserve_installed_version(
        state.installed_version.as_deref(),
        state.managed_version.as_deref(),
        Some(latest),
    ) {
        let needs_repair = state.active_slot_is_managed_npm
            && state.dsh_files_ok
            && !state.active_slot_is_pkg_ready
            && installed_version_has_pkg_release;
        return if needs_repair {
            (Some(newer), true)
        } else {
            (None, false)
        };
    }
    let needs_repair =
        state.active_slot_is_managed_npm && state.dsh_files_ok && !state.active_slot_is_pkg_ready;
    let needs_update = !state.dsh_files_ok || state.installed_version.as_deref() != Some(latest);
    if needs_update || needs_repair {
        (Some(latest.to_string()), true)
    } else {
        (None, false)
    }
}

async fn plan_pkg_directory<H: ProvisioningHost>(
    host: &H,
    state: &LocalStateSnapshot,
) -> PkgDirectoryPlan {
    let latest = host.fetch_latest_pkg().await;
    let latest_fetched = latest.is_ok();
    if let Err(error) = &latest {
        log::warn!("Failed to check the latest dsh pkg directory release: {error}");
    }
    let latest_version = latest
        .as_ref()
        .ok()
        .and_then(|info| download::parse_version_from_tag(&info.tag));
    let high_version = preserve_installed_version(
        state.installed_version.as_deref(),
        state.managed_version.as_deref(),
        latest_version.as_deref(),
    );
    let repair_release_version = if !state.dsh_files_ok {
        high_version
            .clone()
            .or_else(|| latest_version.is_none().then(|| state.managed_version.clone()).flatten())
    } else {
        None
    };
    let release_lookup = repair_release_version.as_deref().or_else(|| {
        (state.active_slot_is_managed_npm
            && state.dsh_files_ok
            && !state.active_slot_is_pkg_ready
            && state.installed_version.is_some()
            && state.installed_version.as_deref() != latest_version.as_deref())
        .then(|| state.installed_version.as_deref())
        .flatten()
    });
    let installed_has_pkg_release = if let Some(version) = release_lookup {
        host.pkg_release_tag_for_version(version)
            .await
            .ok()
            .flatten()
            .is_some()
    } else {
        state.installed_version.is_some()
            && state.installed_version.as_deref() == latest_version.as_deref()
    };
    if let Some(version) = &high_version {
        if state.active_slot_is_managed_npm
            && !state.active_slot_is_pkg_ready
            && !installed_has_pkg_release
        {
            log::warn!(
                "Installed directory core {version} has no published deepseek-harness-pkg 0.3 release yet; keeping it until the pkg directory payload is published"
            );
        } else {
            log::info!(
                "Keeping installed dsh version above the latest pkg release: {version}"
            );
        }
    }
    let (target_version, need_install) = compute_pkg_directory_target(
        state,
        latest_version.as_deref(),
        latest_fetched,
        installed_has_pkg_release,
    );
    PkgDirectoryPlan {
        target_version,
        need_install,
        high_version,
    }
}

/// 纯本地运行时就绪判定（与 `install_dependencies` 的 Record Healing 捷径共享同一口径）。
pub async fn runtime_ready<H: ProvisioningHost>(host: &H) -> Result<bool, String> {
    host.recover_interrupted_pkg_commits().await;
    let state = host
        .inspect_local_state()
        .await
        .map_err(|e| format!("RUNTIME_READY_TASK: {e}"))?;
    Ok(state.all_runtime_files_ready())
}

/// 静默检查是否有高于当前激活 Harness Core 的新版可用（只查不装）。
pub async fn check_dsh_update<H: ProvisioningHost>(
    host: &H,
) -> Result<Option<npm::UpdateInfo>, String> {
    let state = host
        .inspect_local_state()
        .await
        .map_err(|e| format!("DSH_UPDATE_LOCAL_CHECK: {e}"))?;
    if !state.dsh_files_ok || state.format_pending {
        return Ok(None);
    }
    let latest = if state.update_check_uses_pkg() {
        match host.fetch_latest_pkg().await {
            Ok(latest) => download::parse_version_from_tag(&latest.tag),
            Err(e) => {
                log::warn!(
                    "DSH_UPDATE_CHECK_FAILED: cannot resolve the latest dsh release while running {}: {e}",
                    state.active_version.as_deref().unwrap_or_default()
                );
                return Err(e);
            }
        }
    } else {
        match host.fetch_latest_npm().await {
            Ok(latest) => latest,
            Err(error) => {
                log::warn!(
                    "DSH_UPDATE_CHECK_FAILED: cannot resolve the latest dsh version while running {}: {error}",
                    state.active_version.as_deref().unwrap_or_default()
                );
                return Err(error);
            }
        }
    };
    let Some(latest) = latest else {
        return Ok(None);
    };

    match update_prompt(
        state.preview_active,
        Some(latest.as_str()),
        state.active_version.as_deref(),
    ) {
        UpdatePrompt::Available => {
            log::info!(
                "DSH_UPDATE_AVAILABLE: latest {} outranks the active core {}",
                latest,
                state.active_version.as_deref().unwrap_or_default()
            );
            Ok(Some(npm::UpdateInfo {
                version: latest,
                core_asar: state.delivery_mode == DeliveryMode::CoreAsar,
            }))
        }
        UpdatePrompt::NotNewer => {
            log::info!(
                "Suppressing dsh update because latest {} does not outrank the active core {}",
                latest,
                state.active_version.as_deref().unwrap_or_default()
            );
            Ok(None)
        }
        UpdatePrompt::PreviewActive => {
            log::info!("Suppressing dsh update because a preview core is active");
            Ok(None)
        }
    }
}

/// 检查无 pkg provenance 的旧 npm 目录槽位是否真有可用的 PkgDirectory 修复产物。
pub async fn pkg_directory_repair_pending<H: ProvisioningHost>(host: &H) -> bool {
    host.recover_interrupted_pkg_commits().await;
    let Ok(state) = host.inspect_local_state().await else {
        return false;
    };
    if state.delivery_mode != DeliveryMode::PkgDirectory
        || !state.dsh_files_ok
        || !state.active_slot_is_managed_npm
        || state.active_slot_is_pkg_ready
        || state.installed_version.is_none()
    {
        return false;
    }
    let plan = plan_pkg_directory(host, &state).await;
    plan.need_install && plan.target_version.is_some()
}

/// 一键安装/自愈/修复 Harness Core 与 Auxiliary Dependency。
pub async fn install_dependencies<H: ProvisioningHost>(host: &H) -> Result<bool, String> {
    host.escape_inherited_redirection_guard()?;
    let Some(_install_guard) = host.try_lock_install() else {
        log::info!("Installation process already running, skipping");
        return Ok(false);
    };

    host.recover_interrupted_pkg_commits().await;
    let state = host.inspect_local_state().await?;

    if !host.try_with_core_transition(CoreTransitionAction::RecordMappings) {
        log::warn!("[install] record mappings skipped: core transition in progress");
    }

    // 启动自愈捷径（Record Healing）：盘面全部就绪、仅 store.installed 滞后时只补记不重下。
    if state.all_runtime_files_ready() && !state.store_installed {
        if !host.try_with_core_transition(CoreTransitionAction::HealInstalledAndSyncCli) {
            log::warn!("[install] heal skipped: core transition in progress");
        } else {
            log::info!(
                "Runtime files already present although store says not installed, healing installed flag"
            );
        }
        return Ok(false);
    }

    // 辅助依赖补装捷径：核心与 pnpm 就绪，仅缺 npm 或 Windows Git 时不触发核心更新检查。
    if state.dsh_files_ok && state.pnpm_ok && (!state.npm_ok || !state.git_ok) {
        log::info!("Auxiliary dependency missing, provisioning without core update check");
        host.set_and_emit_status(Status::Installing);
        if let Err(e) = host.execute_install(CoreInstallPlan::AuxiliaryOnly).await {
            log::error!("Auxiliary dependency installation failed, resetting status: {e}");
            host.set_and_emit_status(Status::Stopped);
            return Err(e.message);
        }
        sync_cli_link(host);
        return Ok(false);
    }

    let (core_plan, dsh_need_install, optional_pkg_repair) = match state.delivery_mode {
        DeliveryMode::CoreAsar => {
            let latest = host.fetch_latest_pkg().await;
            let latest_version = latest
                .as_ref()
                .ok()
                .and_then(|info| download::parse_version_from_tag(&info.tag));
            let preserve_installed = preserve_installed_version(
                state.installed_version.as_deref(),
                state.managed_version.as_deref(),
                latest_version.as_deref(),
            );
            let dsh_latest = if preserve_installed.is_some() {
                log::info!(
                    "Keeping installed dsh version: {}",
                    preserve_installed
                        .as_deref()
                        .or(state.installed_version.as_deref())
                        .unwrap_or_default()
                );
                None
            } else {
                Some(latest)
            };
            let need = match dsh_latest.as_ref() {
                None => false,
                Some(Ok(latest)) if state.dsh_files_ok => {
                    let legacy_tags = if state.record_tag.is_none() && !state.local_active {
                        host.fetch_pkg_tags().await.unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    let update_version = if state.local_active {
                        state
                            .managed_version
                            .as_deref()
                            .or(state.installed_version.as_deref())
                    } else {
                        state.installed_version.as_deref()
                    };
                    match resolve_installed_update(
                        state.local_active,
                        state.record_commit.as_deref(),
                        state.record_tag.as_deref(),
                        update_version,
                        latest,
                        &legacy_tags,
                    ) {
                        download::UpdateCheck::UpToDate | download::UpdateCheck::HealUpToDate => {
                            if !state.local_active
                                && (state.record_tag.as_deref() != Some(latest.tag.as_str())
                                    || state.record_commit.as_deref()
                                        != Some(latest.commit.as_str()))
                            {
                                log::info!(
                                    "Installed Harness files already at latest release, healing stale record: {} ({})",
                                    latest.tag,
                                    latest.commit
                                );
                                host.heal_pkg_identity(latest.commit.clone(), latest.tag.clone());
                            }
                            false
                        }
                        download::UpdateCheck::UpdateAvailable => {
                            if latest.digest.is_none() {
                                log::warn!(
                                    "New dsh release {} found but trusted digest unavailable (API rate-limited), keeping local install",
                                    latest.tag
                                );
                                false
                            } else {
                                true
                            }
                        }
                    }
                }
                Some(Ok(_)) => true,
                Some(Err(e)) => {
                    log::warn!(
                        "Failed to check latest dsh release info, keeping local install: {}",
                        e
                    );
                    !state.dsh_files_ok
                }
            };
            let plan = if need {
                CoreInstallPlan::CoreAsar(dsh_latest.and_then(Result::ok))
            } else {
                CoreInstallPlan::AuxiliaryOnly
            };
            (plan, need, false)
        }
        DeliveryMode::PkgDirectory => {
            let pkg_plan = plan_pkg_directory(host, &state).await;
            if pkg_plan.need_install && pkg_plan.target_version.is_none() {
                let version = pkg_plan
                    .high_version
                    .as_deref()
                    .or(state.managed_version.as_deref())
                    .unwrap_or("<unknown>");
                return Err(format!(
                    "CORE_REPAIR_UNAVAILABLE: installed directory core {version} is damaged or incomplete and no published deepseek-harness-pkg 0.3 release can repair it; refusing to mark installed or downgrade automatically"
                ));
            }
            let optional_repair = state.all_runtime_files_ready()
                && pkg_plan.need_install
                && pkg_plan.target_version.is_some()
                && state.active_slot_is_managed_npm
                && !state.active_slot_is_pkg_ready;
            let plan = if pkg_plan.need_install {
                CoreInstallPlan::DirectoryCore(pkg_plan.target_version)
            } else {
                CoreInstallPlan::AuxiliaryOnly
            };
            (plan, pkg_plan.need_install, optional_repair)
        }
        DeliveryMode::NpmDirectory => {
            let latest = host.fetch_latest_npm().await;
            let latest_version = latest.as_ref().ok().cloned().flatten();
            let update_version = if state.local_active {
                state
                    .managed_version
                    .as_deref()
                    .or(state.installed_version.as_deref())
            } else {
                state.installed_version.as_deref()
            };
            let preserve_installed =
                version_order(update_version, latest_version.as_deref()) == Some(Ordering::Greater);
            if preserve_installed {
                log::info!(
                    "Keeping installed dsh version above the latest npm release: {}",
                    update_version.unwrap_or_default()
                );
            }
            let target = (!preserve_installed).then_some(latest_version).flatten();
            let need = if preserve_installed {
                false
            } else {
                match (&latest, &target) {
                    (Err(error), _) if state.dsh_files_ok => {
                        log::warn!(
                            "Failed to check the latest dsh version, keeping local install: {error}"
                        );
                        false
                    }
                    (Err(_), _) => true,
                    (_, Some(version)) if state.dsh_files_ok => {
                        update_version != Some(version.as_str())
                    }
                    (_, Some(_)) => true,
                    _ => !state.dsh_files_ok,
                }
            };
            let plan = if need {
                CoreInstallPlan::DirectoryCore(target)
            } else {
                CoreInstallPlan::AuxiliaryOnly
            };
            (plan, need, false)
        }
    };

    if !dsh_need_install && state.npm_ok && state.pnpm_ok && state.git_ok {
        log::info!("Dependencies already installed and up to date, skipping installation");
        if !state.store_installed {
            host.mark_store_installed();
        }
        sync_cli_link(host);
        return Ok(false);
    }

    log::info!("Dependencies missing or outdated, starting installation process");
    host.set_and_emit_status(Status::Installing);
    let updated = match host.execute_install(core_plan).await {
        Ok(updated) => updated,
        Err(failure) => {
            let deferred_repair = can_defer_pkg_repair_failure(optional_pkg_repair, &failure);
            if failure.service_restored {
                host.set_and_emit_status(Status::Running);
            } else {
                host.set_and_emit_status(Status::Stopped);
            }
            if deferred_repair {
                log::warn!(
                    "CORE_PKG_REPAIR_DEFERRED: optional Linux pkg directory repair failed, keeping intact legacy core: {}",
                    failure.message
                );
                return Ok(false);
            }
            log::error!("Installation failed, resetting status: {}", failure.message);
            return Err(failure.message);
        }
    };
    log::debug!("Installation completed, marked as installed");
    host.mark_store_installed();
    sync_cli_link(host);
    Ok(updated)
}

fn sync_cli_link<H: ProvisioningHost>(host: &H) {
    if !host.try_with_core_transition(CoreTransitionAction::SyncCliLink) {
        log::warn!("[install] cli link sync skipped: core transition in progress");
    }
}
