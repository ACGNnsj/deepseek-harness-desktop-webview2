//! 单插件升级/卸载：`dsh plugin --profile <当前档案> update/remove <id>`。
//! 与安装共用环境准备（shim、pnpm 选版、停止服务）与 allowBuilds 重试；
//! 卸载后核验 profile 清单，插件仍被引用时走离线卸载兜底（受保护包除外）。

use crate::app_services::{ensure_services};
use crate::service::workflow::instances::ProfileCtx;
use crate::{AppHandle, config};
use std::ffi::OsString;
use std::path::Path;

use crate::service::cli;
use crate::service::core;
use crate::service::workflow;

use super::artifact::{ensure_plugin_entry_built, installed_package_name};
use super::build_plugin_envs;
use super::diagnose::{
    IncompatibleVersion, PolicyBlockedVersion, git_transport_hint, incompatible_versions,
    network_error_hint, pick_error_message, policy_blocked_versions,
    policy_verification_network_failure, store_mismatch_hint,
};
use super::errors;
use super::harness_prefer_bundled_pnpm;
use super::is_actionable_plugin_ref;
use super::is_installed;
use super::new_process_owner;
use super::pnpm::ensure_pnpm;
use super::profile_dir;
use super::run_plugin_with_allow_build_retry;
use super::uninstall_recovery;
use crate::service::plugin::update::known_latest;
use crate::service::profile::profile_release_age_excluded;

/// 批量升级：每个条目是 `<id>` 或 `<id>@<版本>`，两者走的路不同。
///
/// - 带版本（面板的升级入口一直显示着目标版本，所以这是常态）：直接显式安装那个版本
///   （见 [`install_targets`]）——不猜、不从声明范围里挑，于是「来源被钉死」「探测缓存
///   没命中」都不会再让升级落空；
/// - 不带版本（面板没探测到新版本、修复入口、外部调用）：先用宿主自己的探测补齐目标
///   （见 [`resolve_missing_targets`]），补不上才沿用 `dsh plugin update <id> --latest`
///   让 pnpm 在声明范围内挑最新，再逐项核验是否真的落地（见 [`update_to_latest`]）。
///
/// 逐项核验的结果汇总成一条错误消息（见 [`update_failure_payload`]）：两个阶段各自的结算都
/// 保留下来，前一段装上的目标不会被后一段的一般错误抹掉（见 [`UpdateFailure`]）。
pub async fn update_many(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    specs: &[String],
) -> Result<(), String> {
    let _operation = super::acquire_operation_lock(&ensure_services(app_handle).plugin).await?;
    let mut requested: Vec<(String, Option<String>)> =
        specs.iter().map(|spec| split_upgrade_spec(spec)).collect();
    if requested.iter().any(|(_, version)| version.is_none()) {
        resolve_missing_targets(ctx, app_handle, &mut requested).await;
    }
    let explicit: Vec<(String, String)> = requested
        .iter()
        .filter_map(|(id, version)| Some((id.clone(), version.clone()?)))
        .collect();
    let implicit: Vec<String> = requested
        .iter()
        .filter(|(_, version)| version.is_none())
        .map(|(id, _)| id.clone())
        .collect();
    let mut failures = Vec::new();
    if !explicit.is_empty() {
        failures.extend(install_targets(ctx, app_handle, &explicit).await);
    }
    if !implicit.is_empty() {
        failures.extend(update_to_latest(ctx, app_handle, &implicit).await);
    }
    match update_failure_payload(failures) {
        Some(message) => Err(message),
        None => Ok(()),
    }
}

pub(crate) async fn upgrade_recovery(
    ctx: &ProfileCtx,
    app: &AppHandle,
    ids: &[String],
) -> Result<(), String> {
    use crate::service::plugin::{ProfilePackageJson, compat, watch};

    let _operation = super::acquire_operation_lock(&ensure_services(app).plugin).await?;
    let runtime = core::active_version(app).ok_or("PLUGIN_RECOVERY_NO_RUNTIME")?;
    let profile = profile_dir(app, ctx.profile());
    let manifest_path = profile.join("package.json");
    let read_path = manifest_path.clone();
    let manifest = tokio::task::spawn_blocking(move || std::fs::read(&read_path))
        .await
        .map_err(|e| format!("PLUGIN_RECOVERY_READ: {e}"))?
        .map_err(|e| format!("PLUGIN_RECOVERY_READ: {e}"))?;
    let profile_manifest: ProfilePackageJson = serde_json::from_slice(&manifest)
        .map_err(|e| format!("PLUGIN_RECOVERY_PARSE: {e}"))?;
    let installed = watch::list(ctx, app);
    let mut targets = Vec::new();
    for id in ids {
        let unavailable = || format!("NO_COMPATIBLE_PLUGIN_UPGRADE: {id}");
        let spec = profile_manifest.dependencies.get(id).ok_or_else(unavailable)?;
        if !is_actionable_plugin_ref(id) || id.trim() != id || !registry_dependency(spec) {
            return Err(unavailable());
        }
        let current = installed
            .iter()
            .find(|p| p.id == *id && p.name == *id && p.bundled && !p.internal)
            .and_then(|p| semver::Version::parse(&p.version).ok())
            .ok_or_else(unavailable)?;
        let registry = super::packument(app, id)
            .await
            .ok_or_else(|| format!("PLUGIN_RECOVERY_REGISTRY: {id}"))?;
        let target = compat::recovery_upgrade(&registry, &runtime, &current).ok_or_else(unavailable)?;
        targets.push((id.clone(), target.to_string()));
    }
    if targets.is_empty()
        || core::active_version(app).as_ref() != Some(&runtime)
        || profile_dir(app, ctx.profile()) != profile
        || tokio::task::spawn_blocking(move || std::fs::read(&manifest_path))
            .await
            .ok()
            .and_then(Result::ok)
            != Some(manifest)
    {
        return Err("PLUGIN_RECOVERY_STALE".into());
    }
    if let Some(message) = update_failure_payload(install_targets(ctx, app, &targets).await) {
        return Err(message);
    }
    for (id, target) in targets {
        if installed_package_version(&profile, &id).as_deref() != Some(&target) {
            return Err(format!("PLUGIN_RECOVERY_TARGET_NOT_INSTALLED: {id}@{target}"));
        }
    }
    Ok(())
}

/// 面板没给出目标版本的条目：宿主自己探一次 registry 再决定精确目标。
///
/// 前端只在探测缓存命中时才知道目标版本，缓存没命中（面板没刷新过、探测被限流或
/// 失败）时条目会退化成 `<id>`，而只靠 `--latest` 又要看 pnpm 的发布时长窗口脸色。
/// 宿主这里补一次探测（带 TTL 缓存，命中时零请求），把「确实有更新」的条目升级成
/// 精确目标，让升级结果不再取决于某一次 UI 快照。
async fn resolve_missing_targets(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    requested: &mut [(String, Option<String>)],
) {
    if let Err(e) = crate::service::plugin::update::refresh(ctx, app_handle).await {
        log::warn!("failed to probe plugin updates before upgrading: {e}");
        return;
    }
    let profile = profile_dir(app_handle, ctx.profile());
    for (id, version) in requested.iter_mut() {
        if version.is_some() {
            continue;
        }
        let Some(latest) = known_latest(ctx, app_handle, id) else {
            continue;
        };
        if !is_registry_version(&latest)
            || installed_package_version(&profile, id).as_deref() == Some(latest.as_str())
        {
            continue;
        }
        *version = Some(latest);
    }
}

/// 显式安装一批精确目标（一次 pnpm 调用处理整批），并逐项核验是否真的落地。
///
/// `pnpm add <id>@<version>` 直接请求那个版本，声明里钉死来源（catalog 条目 / git ref /
/// `link:` 本地目录 / 精确版本）也照样被改写到目标版本——这正是「用户授权过那个新版本、
/// 升级却始终停在旧版本」的唯一出路。
///
async fn install_targets(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    targets: &[(String, String)],
) -> Vec<UpdateFailure> {
    let profile = profile_dir(app_handle, ctx.profile());
    let specs: Vec<String> = targets
        .iter()
        .map(|(id, version)| format!("{id}@{version}"))
        .collect();
    let ids: Vec<String> = targets.iter().map(|(id, _)| id.clone()).collect();
    let before: Vec<Option<String>> = ids
        .iter()
        .map(|id| dependency_fingerprint(&profile, id))
        .collect();
    if let Err(e) = run_plugin_command(ctx, app_handle, &ids, "add", &specs).await {
        return UpdateFailure::stage(&specs, e);
    }
    let mut failures = Vec::new();
    for (index, (id, version)) in targets.iter().enumerate() {
        if let Err(e) =
            verify_update_landed(ctx, app_handle, id, before[index].as_deref(), Some(version)).await
        {
            failures.push(UpdateFailure::new(id, e));
        }
    }
    failures
}

/// 没有目标版本的条目：`dsh plugin update <id> --latest` 让 pnpm 在声明范围内挑最新，
/// 逐项核验没落地的那些再尝试一次显式安装（见 [`force_upgrade_spec`]，只对已授权过的目标
/// 动手；未授权的先由前端走授权流程）。
async fn update_to_latest(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    ids: &[String],
) -> Vec<UpdateFailure> {
    let profile = profile_dir(app_handle, ctx.profile());
    let before: Vec<Option<String>> = ids
        .iter()
        .map(|id| dependency_fingerprint(&profile, id))
        .collect();
    let args = update_pnpm_args(ids);
    if let Err(e) = run_plugin_command(ctx, app_handle, ids, "update", &args).await {
        return UpdateFailure::stage(ids, e);
    }
    let mut failures = Vec::new();
    let mut forced = Vec::new();
    for (index, id) in ids.iter().enumerate() {
        match verify_update_landed(ctx, app_handle, id, before[index].as_deref(), None).await {
            Ok(()) => {}
            Err(e) => match force_upgrade_spec(id, &e) {
                Some(spec) => forced.push(spec),
                None => failures.push(UpdateFailure::new(id, e)),
            },
        }
    }
    if forced.is_empty() {
        return failures;
    }
    log::warn!("dsh plugin update was blocked by the declared source, forcing {forced:?}");
    let forced_ids: Vec<String> = forced
        .iter()
        .map(|spec| split_upgrade_spec(spec).0)
        .collect();
    if let Err(e) = run_plugin_command(ctx, app_handle, &forced_ids, "add", &forced).await {
        failures.extend(UpdateFailure::stage(&forced, e));
        return failures;
    }
    for (index, id) in ids.iter().enumerate() {
        let target = format!("{id}@");
        if !forced.iter().any(|spec| spec.starts_with(&target)) {
            continue;
        }
        if let Err(e) = verify_update_landed(
            ctx, app_handle, id, before[index].as_deref(), None,
        )
        .await
        {
            failures.push(UpdateFailure::new(id, e));
        }
    }
    failures
}


/// 批量卸载：单次 `dsh plugin remove <id1> <id2> ...`，随后逐项核验 profile 清单，
/// 仍被引用时走离线卸载兜底（第三方可卸载插件），最后级联清理各自的单插件快照。
pub async fn remove_many(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    ids: &[String],
) -> Result<(), String> {
    let _operation = super::acquire_operation_lock(&ensure_services(app_handle).plugin).await?;
    let command_result = run_plugin_command(ctx, app_handle, ids, "remove", ids).await;
    let _process = super::acquire_process_lock(&ensure_services(&app_handle).plugin).await?;
    let mut failures = Vec::new();
    for id in ids {
        // `dsh plugin remove` 以子进程退出码为准，可能出现「命令成功但插件仍在」的
        // 边界（如 bundle 层残留、pnpm 静默失败）；node_modules / lockfile 损坏时
        // （典型：安装只写入了 profile 清单而产物缺失，见 issue #90）pnpm 甚至会
        // 直接失败。两种情形统一核验 profile 清单：只要插件仍被引用就回落离线卸载
        // （直接改清单 + 删目录 + 清 lockfile），确保插件真正移除
        // （参考 dsh-market 的「卸载后核验」约定：确认插件离开 profile 才算成功）。
        if is_installed(ctx, app_handle, id) {
            // 第三方可卸载插件才允许离线兜底；核心/官方等受保护包即使残留也不强删
            // （`uninstall_recovery` 对它们会拒绝）。
            if is_actionable_plugin_ref(id) {
                let outcome = match &command_result {
                    Ok(()) => "reported success".to_string(),
                    Err(e) => format!("failed: {e}"),
                };
                log::warn!(
                    "dsh plugin remove {outcome} but {id} is still referenced by profile manifest; forcing offline uninstall"
                );
                match uninstall_recovery(ctx, app_handle, id) {
                    Ok(()) => {
                        // 离线兜底成功：插件已真正从 profile 移除，清除历史错误，避免
                        // 前端残留异常标记（best-effort）。
                        if let Err(e) = errors::clear(app_handle, id) {
                            log::warn!("failed to clear plugin error for {id}: {e}");
                        }
                    }
                    Err(e) => failures.push(format!("{id}: {e}")),
                }
            } else {
                // 受保护包：命令失败则如实上报（不要把失败误报为成功），成功则仅告警。
                if let Err(e) = &command_result {
                    failures.push(format!("{id}: {e}"));
                }
                log::warn!(
                    "dsh plugin remove reported success but protected package {id} is still referenced by profile manifest; skipping offline uninstall"
                );
            }
        }
        // 卸载级联清理单插件快照（best-effort）：只有插件确实离开 profile 才删。
        // 离线兜底失败或受保护包残留时插件仍在，快照是用户唯一的回滚手段，必须保留
        // （issue #303：插件已移除则快照随之失效，避免残留孤儿快照占用存储）。
        if !is_installed(ctx, app_handle, id) {
            super::super::snapshot::delete_best_effort(ctx, app_handle, id);
        }
    }
    // 与单插件卸载的原语义一致：以「条目是否真的离开 profile」为准。命令以非 0
    // 退出但插件已被移走时不报错（卸载已达成），只有仍残留且兜底也失败才算失败。
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("\n"))
    }
}

/// `dsh plugin` 的参数：`plugin --profile <档案> <action> <sub_args...>`。
///

mod failures;
mod runner;
#[cfg(test)]
mod tests;

use failures::*;
use runner::*;
pub(super) use runner::single_plugin_args;
