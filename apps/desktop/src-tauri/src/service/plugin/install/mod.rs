//! 预装插件安装：校验选中项、准备环境（pnpm/dsh shim、按需补齐捆绑 pnpm、
//! 停止运行中的服务），随后调用 `dsh plugin --profile web add <specs...>`，
//! 成功后执行 Windows 极简模式专项修复。
//!
//! pnpm 对两类构建脚本默认不放行、缺白名单时报硬错误：
//! 1. git 托管插件的 `prepare` 构建（`ERR_PNPM_GIT_DEP_PREPARE_NOT_ALLOWED`）——
//!    其允许键随 pnpm 的克隆方式变化（git+ssh#sha / codeload tar.gz），无法预先确定；
//! 2. 传递依赖的原生构建（如 `node-pty`，`ERR_PNPM_IGNORED_BUILDS`）。
//!    因此从 pnpm 错误输出解析它建议的允许键，写入 profile 的
//!    `pnpm-workspace.yaml` 后重试，直至成功或无可解析项。
//!
//! pnpm 10 与 11 对放行项的配置键与输出形式不同（均由各自报错提示决定，只能运行期
//! 读取，见 [`allowlist::parse_allowlist_keys`] 与 [`allowlist::apply_allow_build_keys`]）：
//! - pnpm 10（旧 store 复用用户版）只认 `onlyBuiltDependencies`（list 形式）；
//! - pnpm 11（捆绑版）认 `allowBuilds`（map 形式）。
//!   应用会把同一批包名同时写入这两个键，保证任一版本 pnpm 都能读到放行项。
//!
//! 关键陷阱：pnpm v11 在 `allowBuilds` 阻断时可能仍以 **exit 0** 退出（假成功），
//! 所以重试逻辑不能只看退出码（见 [`run_plugin_with_allow_build_retry`]），安装成功
//! 后还会核验 `node_modules` 产物是否真实落盘（见 [`artifact::verify_installed_products`]），
//! 并就地补构建缺失的声明入口（见 [`artifact::ensure_plugin_entry_built`]）。
//!
//! 模块划分（`install/`）：
//! - [`self`]：安装编排入口（install / install_specs / install_internal）与 allowBuilds 重试循环
//! - [`single`]：批量升级/卸载（`dsh plugin update/remove`，卸载后核验 + 离线兜底）
//! - [`spec`]：安装 spec 准备（内置插件捆绑目录、GitHub 简写规范化、Windows 引号、包名解析）
//! - [`inspect`]：安装前只读兼容性检查（registry `latest` + DSH 家族 peer 判定）
//! - [`env`]：`dsh plugin` 子进程环境（$DSH_HOME 隔离、git HTTPS 强制）
//! - [`pnpm`]：pnpm 选版与版本探测（store 主版本感知、捆绑版补齐、有界 probe 监控）
//! - [`allowlist`]：构建放行白名单解析与 pnpm-workspace.yaml 写回
//! - [`diagnose`]：失败输出解析（网络 / git 传输层 / ANSI 清洗与消息挑选）
//! - [`artifact`]：安装产物落盘核验（防「假成功」）+ 声明入口就地补构建
use tauri_specta::Event as _;

use crate::app_services::{RuntimeCaches, ensure_services};
use crate::service::workflow::instances::ProfileCtx;
use crate::service::cli;
use crate::service::core;
use crate::service::profile::{
    allow_profile_release_age, profile_dir_of, release_age_excludes_at,
};
use crate::{AppHandle, Window, config};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use tauri::Emitter;

// plugin 兄弟模块的再导出：子模块经 `super::` 统一从这里取，跨模块边界只在此定义。
pub(crate) use super::ensure_profile_npmrc;
pub(crate) use super::errors;
pub(crate) use super::installed::{installed_name, is_installed, profile_dir};
pub(crate) use super::preset::{
    PreinstallPluginInfo, bundled_dep_spec, bundled_plugin_dir, load_presets,
};
pub(crate) use super::process::{
    PREINSTALL_LOG_EVENT, PidGuard, PreinstallLogPayload, ProcessOwner, acquire_operation_lock,
    acquire_process_lock, new_process_owner, register_install_cancel, run_plugin_process,
};
pub(crate) use super::recovery::is_actionable_plugin_ref;
pub(crate) use super::uninstall_recovery;
pub(crate) use crate::service::profile::ensure_profile_pnpm_policy;
mod allowlist;
mod artifact;
mod diagnose;
mod env;
mod inspect;
mod pnpm;
mod single;
mod spec;

// 子模块对外 API：plugin 兄弟模块（verify / internal 等）与安装编排共用
pub(crate) use env::{build_plugin_envs, system_ca_args};
pub use inspect::inspect_specs;
pub(crate) use inspect::packument;
pub(crate) use pnpm::{
    MIN_TRUSTED_PNPM_MAJOR, StoreCompat, bundled_pnpm_store_compat, harness_prefer_bundled_pnpm,
    harness_prefer_bundled_pnpm_from, pnpm_major_version_at_bounded, profile_store_dir,
    user_pnpm_store_compat,
};
pub(crate) use single::upgrade_recovery;
pub use single::{remove_many, update_many};
// 版本兼容性/发布时长两类拦截的解析结果都要跨到 `bridge`（前端逐项确认后授权），在此定义出口
pub(crate) use diagnose::trust_policy_rejection;
pub(super) use diagnose::incompatible_versions;
pub use diagnose::{IncompatibleVersion, PolicyBlockedVersion};
use allowlist::{add_allow_build_keys, parse_allowlist_keys};
use artifact::{ensure_plugin_entry_built, verify_installed_products};
use diagnose::{
    diagnostic_suffix, git_transport_hint, network_error_hint,
    pick_error_message, policy_blocked_versions, policy_verification_network_failure,
    pnpm_execution_failed, release_age_policy_rejected, store_mismatch_hint,
};
/// 一次安装操作的目标：`id` 是稳定标识（错误记录 / 快照 / bundles 对账），
/// `name` 是 `node_modules` 下的目录名（产物核验与入口补构建用，无法解析时为
/// `None`，此时跳过这两步），`spec` 是最终交给 `dsh plugin add` 的参数。
#[derive(Debug, Clone)]
pub(crate) struct InstallTarget {
    pub id: String,
    pub name: Option<String>,
    pub spec: String,
}
pub async fn install(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    ids: &[String],
) -> Result<(), String> {
    let targets = preset_targets(app_handle, ids)?;
    install_with_cancel_cleanup(ctx, app_handle, &targets).await
}
/// 内置插件启动自愈专用入口：取消信号会阻止被结束的 pnpm/dsh 进程再次进入
/// allowBuilds 重试，确保硬上限之后不会悄悄拉起下一棵进程树。
pub(crate) async fn install_internal(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    ids: &[String],
    cancel: tokio::sync::watch::Receiver<bool>,
    owner: ProcessOwner,
    operation: &tokio::sync::OwnedMutexGuard<()>,
) -> Result<(), String> {
    let targets = preset_targets(app_handle, ids)?;
    install_with_guard(ctx, app_handle, targets, Some(cancel), owner, operation).await
}
/// 按原始 spec 安装（插件市场 / 手动输入）：与预装路径共用同一套编排，只是目标
/// 不再来自预设清单，因而没有捆绑目录与版本矩阵——spec 原样交给 pnpm 解析。
pub async fn install_specs(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    specs: &[String],
) -> Result<(), String> {
    let targets = spec_targets(app_handle, specs)?;
    if targets.is_empty() {
        return Err("PLUGIN_SPECS_EMPTY: no plugin specs provided".to_string());
    }
    install_with_cancel_cleanup(ctx, app_handle, &targets).await
}
/// 安装被取消后的收尾：把「本次安装写进清单、却没装完」的插件离线卸载；安装前就在
/// 清单里的插件属于更新，直接卸载会连用户原本的插件一起丢掉。
async fn install_with_cancel_cleanup(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    targets: &[InstallTarget],
) -> Result<(), String> {
    let installed_before = super::installed::declared_packages(ctx, app_handle);
    let result = install_with_cancel(ctx, app_handle, targets.to_vec(), new_process_owner()).await;
    let Err(error) = result else {
        return result;
    };
    if !error.starts_with(super::process::OPERATION_CANCELLED_PREFIX) {
        return Err(error);
    }
    cleanup_cancelled_install(ctx, app_handle, targets, installed_before.as_ref(), error).await
}
/// 半装插件 = 安装前不在清单、安装后进了清单的包名。判定用包名而不是预设 id：清单登
/// 记的是包名，两者不同的插件按 id 判定会把已装插件误认成新装。
fn half_installed_plugins(
    targets: &[InstallTarget],
    installed_before: Option<&std::collections::HashSet<String>>,
    installed_now: Option<&std::collections::HashSet<String>>,
) -> Vec<String> {
    let (Some(before), Some(now)) = (installed_before, installed_now) else {
        return Vec::new();
    };
    targets
        .iter()
        .filter_map(|target| target.name.clone())
        .filter(|name| !before.contains(name) && now.contains(name))
        .collect()
}
async fn cleanup_cancelled_install(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    targets: &[InstallTarget],
    installed_before: Option<&std::collections::HashSet<String>>,
    error: String,
) -> Result<(), String> {
    let installed_now = super::installed::declared_packages(ctx, app_handle);
    let half_installed = half_installed_plugins(targets, installed_before, installed_now.as_ref());
    if half_installed.is_empty() {
        return Err(error);
    }
    let _operation = match acquire_operation_lock(&ensure_services(&app_handle).plugin).await {
        Ok(operation) => operation,
        Err(lock_error) => {
            return Err(format!("{error}; PLUGIN_CANCEL_CLEANUP_FAILED: {lock_error}"));
        }
    };
    let mut cleanup_errors = Vec::new();
    for name in half_installed {
        if !is_actionable_plugin_ref(&name) {
            log::warn!("PLUGIN_CANCEL_CLEANUP_SKIPPED: protected package {name}");
            continue;
        }
        if let Err(cleanup) = uninstall_recovery(ctx, app_handle, &name) {
            cleanup_errors.push(format!("{name}: {cleanup}"));
        }
    }
    if cleanup_errors.is_empty() {
        Err(error)
    } else {
        Err(format!(
            "{error}; PLUGIN_CANCEL_CLEANUP_FAILED: {}",
            cleanup_errors.join("; ")
        ))
    }
}
fn ensure_not_cancelled(
    cancel: Option<&tokio::sync::watch::Receiver<bool>>,
) -> Result<(), String> {
    if cancel.is_some_and(|signal| *signal.borrow()) {
        return Err("PLUGIN_OPERATION_CANCELLED: plugin operation was cancelled".to_string());
    }
    Ok(())
}
async fn with_cancel<T>(
    future: impl std::future::Future<Output = T>,
    cancel: Option<&tokio::sync::watch::Receiver<bool>>,
) -> Result<T, String> {
    ensure_not_cancelled(cancel)?;
    tokio::pin!(future);
    match cancel {
        Some(signal) => {
            let mut wait = signal.clone();
            tokio::select! {
                value = &mut future => Ok(value),
                _ = wait.wait_for(|cancelled| *cancelled) => {
                    Err("PLUGIN_OPERATION_CANCELLED: plugin operation was cancelled".to_string())
                }
            }
        }
        None => Ok(future.await),
    }
}
async fn install_with_cancel(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    targets: Vec<InstallTarget>,
    owner: ProcessOwner,
) -> Result<(), String> {
    let operation = acquire_operation_lock(&ensure_services(&app_handle).plugin).await?;
    let (_cancel_guard, cancel) = register_install_cancel(&ensure_services(app_handle).plugin,
        owner);
    install_with_guard(ctx, app_handle, targets, Some(cancel), owner, &operation).await
}
async fn install_with_guard(
    ctx: &ProfileCtx,
    app_handle: &AppHandle,
    targets: Vec<InstallTarget>,
    cancel: Option<tokio::sync::watch::Receiver<bool>>,
    owner: ProcessOwner,
    _operation: &tokio::sync::OwnedMutexGuard<()>,
) -> Result<(), String> {
    if targets.is_empty() {
        return Err("PREINSTALL_EMPTY: no plugins selected".to_string());
    }
    let requested = targets;
    ensure_not_cancelled(cancel.as_ref())?;

    // 规范化后 `git+...` 前缀即 git 托管依赖：pnpm 安装时需要实际可用的 git
    // （见下方预检）；npm 包名（如 `dshmarket`）与 `link:` 本地依赖无需 git。
    let needs_git = requested.iter().any(|t| t.spec.starts_with("git+"));

    // git 托管插件安装前预检（issue #369）：Linux/macOS 完全依赖系统 git（不在
    // 空白 Windows 自动配置范围，`config::git_runtime_ready` 非 Windows 恒真），
    // 系统缺 git 时 `pnpm spawn git` 直接 ENOENT，用户只看到裸错误 + 误导性的
    // allowBuilds 提示。启动子进程前实际探测 git 可执行能否运行，缺失时给出
    // 可读失败原因与修复指引，而不是等 pnpm 装到一半才失败。
    if needs_git && !env::git_available(app_handle) {
        return Err(
            "GIT_NOT_FOUND: selected plugins include git-hosted dependencies, but no usable git \
             was found on this system. Install git (e.g. Debian/Ubuntu: `sudo apt install git`; \
             macOS: `brew install git`) or uncheck those plugins and retry."
                .to_string(),
        );
    }

    // 确保 pnpm/dsh shim 存在
    cli::ensure_shims(app_handle)?;

    let node = crate::service::workflow::node_executable(app_handle)?;
    if !node.exists() {
        return Err("NODE_NOT_FOUND: Node.js runtime missing".to_string());
    }

    let window = crate::utils::operation_window(app_handle, ctx.profile())
        .ok_or("WINDOW_NOT_FOUND: current profile window missing")?;

    // 选定/补齐安装用的 pnpm：返回是否应强制使用捆绑版（版本感知，见 ensure_pnpm）
    let prefer_bundled_pnpm = pnpm::ensure_pnpm(ctx, app_handle, &window, owner).await?;
    // 首次安装可能早于服务启动；提前写入非交互清理配置，避免 pnpm 在无 TTY
    // 环境以 ERR_PNPM_ABORTED_REMOVE_MODULES_DIR_NO_TTY 中止（issue #130）。
    super::ensure_profile_npmrc(ctx, app_handle)?;
    // 旧档案可能由早期版本创建，没有同步 Harness 的最小发布时间例外；补齐
    // 精确的已审查 zod 版本，避免 registry 元数据瞬时失败阻断插件安装（issue #222）。
    super::ensure_profile_pnpm_policy(app_handle, ctx.profile())?;
    // 安装/升级前自动快照已安装的插件（覆盖式），失败仅告警不阻断安装
    // （issue #303：自动快照失败不阻塞主流程，避免升级被陈旧快照问题拖垮）。
    // 这里**不再**为了快照停掉运行中的服务：插件包只会被随后的 pnpm 改写，先停服对
    // 快照一致性没有帮助，却让用户看到一次「服务被重启」；是否重启交给结算后的提示。
    for target in &requested {
        if is_installed(ctx, app_handle, &target.id) {
            super::snapshot::create_best_effort(ctx, app_handle, &target.id);
        }
    }

    let envs = build_plugin_envs(ctx, app_handle, prefer_bundled_pnpm, true)?;
    ensure_not_cancelled(cancel.as_ref())?;
    let (targets, dsh_bin, cwd) =
        resolve_install_targets(app_handle, &requested, cancel.as_ref()).await?;
    ensure_not_cancelled(cancel.as_ref())?;
    if !config::core_entry_exists(&ensure_services(app_handle).caches.catalogs, &dsh_bin) {
        return Err("HARNESS_NOT_FOUND: dsh CLI missing".to_string());
    }
    let specs: Vec<&str> = targets.iter().map(|t| t.spec.as_str()).collect();

    // 拼装命令行参数
    let profile = ctx.profile().to_owned();
    let profile_path = profile_dir_of(app_handle, &profile);
    let mut args = plugin_cli_prefix(app_handle, &dsh_bin, &node)?;
    args.extend([
        dsh_bin.as_os_str().to_os_string(),
        OsString::from("plugin"),
        OsString::from("--profile"),
        OsString::from(&profile),
        OsString::from("add"),
    ]);
    args.extend(specs.iter().map(OsString::from));

    // 日志打印实际传给 dsh 的 spec（此前打印 id 会误导排查：安装用的是 spec）
    log::info!("Running dsh plugin install for {specs:?}");

    // `dsh plugin add` 在 profile 目录里驱动 pnpm。pnpm v11 会拦下 git 托管
    // 插件的 prepare 构建与传递原生依赖（见模块头注），其允许键不可预知，因此
    // 失败时解析输出里印出的 `allowBuilds` 键写回 profile 的 pnpm-workspace.yaml
    // 后重试，直至成功或再无键可加（升级路径同样依赖该重试，见
    // [`run_plugin_with_allow_build_retry`]）。
    let (exit_code, last_output, last_attempt) = run_plugin_install_with_transient_retry(
        ctx, app_handle,
        &node,
        &args,
        &cwd,
        &envs,
        &window,
        "install",
        cancel.as_ref(),
        owner,
    )
    .await?;

    let (exit_code, last_output, last_attempt) =
        if exit_code != 0 && heal_locked_release_age(&profile_path, &last_attempt) {
            run_plugin_install_with_transient_retry(
                ctx, app_handle,
                &node,
                &args,
                &cwd,
                &envs,
                &window,
                "install",
                cancel.as_ref(),
                owner,
            )
            .await?
        } else {
            (exit_code, last_output, last_attempt)
        };

    if exit_code != 0 {
        log::error!("dsh plugin install failed with exit code {exit_code}");
        // 先无条件落一行 pnpm 原始诊断：后面的分类文案（网络 / store 指引）会丢掉细节，
        // 而用户贴进 issue 的日志必须能看到 pnpm 究竟报了什么。
        let detail = pick_error_message(&last_output, None);
        if !detail.is_empty() {
            log::error!("dsh plugin install diagnostic: {detail}");
        }
        // 版本兼容性拒绝：dsh 在 pnpm 之前核对声明的 DSH peer 依赖，未授权精确版本
        // 即整批拒绝（不下载、不构建）。这不是安装故障而是待用户授权的清单，解析成
        // 精确三元组交给前端走「勾选授权 → 重试」。必须排在网络/store 分类之前：
        // 该拒绝几乎没有 pnpm 输出，落到通用分支只会给出一段用户无从下手的纯文本。
        let incompatible = incompatible_versions(&last_attempt);
        if !incompatible.is_empty() {
            log::warn!(
                "dsh rejected the install for incompatible plugin versions: {incompatible:?}"
            );
            let payload = serde_json::to_string(&incompatible)
                .map_err(|e| format!("PREINSTALL_SERIALIZE: {e}"))?;
            return Err(format!("PLUGIN_VERSION_INCOMPATIBLE: {payload}"));
        }
        // 信任策略拒绝：与发布时长门禁共用同一句标题，但说的是用户自己的依赖被降级。它必须
        // 排在一切改写之前，且错误前缀刻意不进任何兜底分类，否则内置插件会把真实失败吞成
        // 「安装成功」（见 [`trust_policy_rejection`]）。
        if trust_policy_rejection(&last_attempt) {
            log::warn!("pnpm trust policy rejected the profile lockfile");
            return Err(format!(
                "PREINSTALL_TRUST_POLICY: dsh plugin exited with code {exit_code} (pnpm trust policy rejected the lockfile)"
            ));
        }
        // 真实的发布时长策略违规：档案已经声明/装了太新的版本，pnpm 的 lockfile 校验
        // 不放行，于是**每一次**插件操作都会在这里失败。它不是安装故障，也不是网络问题
        // （发布时间都拿到了），重试毫无意义——解析成精确 `包名@版本` 交给前端，由用户
        // 明确授权后写进档案的 `minimumReleaseAgeExclude` 再重跑。同样排在网络分类之前。
        let policy_blocked = policy_blocked_versions(&last_attempt);
        if !policy_blocked.is_empty() {
            log::warn!(
                "pnpm release-age policy rejected {} profile entries: {policy_blocked:?}",
                policy_blocked.len()
            );
            let payload = serde_json::to_string(&policy_blocked)
                .map_err(|e| format!("PREINSTALL_SERIALIZE: {e}"))?;
            return Err(format!("PLUGIN_POLICY_BLOCKED: {payload}"));
        }
        // 解析不出精确条目（pnpm 文案改版、违规条目来自用户自己的依赖）时，策略标记可能被
        // `pick_error_message` 的 8 行截断丢掉，内置插件就再也进不了离线兜底（#1348）。
        // 按**原始输出**先做一次稳定分类，把标题显式写进错误里。
        //
        // 拉取元数据失败时 pnpm 会把条目直接判成违规，那种是网络问题（见
        // [`policy_verification_network_failure`]），要留给下面的网络分类去重试。
        if release_age_policy_rejected(&last_attempt)
            && !policy_verification_network_failure(&last_attempt)
        {
            log::warn!(
                "pnpm release-age policy rejected the profile lockfile without parseable entries"
            );
            return Err(format!(
                "PREINSTALL_FAILED: dsh plugin exited with code {exit_code} (lockfile failed supply-chain policy check; minimumReleaseAge)"
            ));
        }
        // 区分 git 传输层失败与 allowBuilds 构建门禁：前者是 pnpm 走了 git+ssh
        // （用户环境无 SSH 配置），后者才是补充白名单可自愈的。传输层错误给出
        // 可读指引，避免用户被 dsh 那条 allowBuilds 提示误导。
        //
        // 分类一律只读**最后一次尝试**的输出：`last_output` 是历次 allowBuilds 重试的
        // 拼接串，早先一次的网络字样（`fetch failed`/`econnreset` 等）会给最终一次的真·
        // 发布时间违规「背书」，把失败原因整体归错。拼接串仍只用于日志与用户可见的诊断文本。
        let network_error = network_error_hint(&last_attempt).is_some()
            || policy_verification_network_failure(&last_attempt)
            || (exit_code == 3 && last_attempt.trim().is_empty());
        let hint = git_transport_hint(&last_attempt);
        let store_hint = store_mismatch_hint(&last_attempt);
        let network_hint = network_error.then_some(
            "NETWORK_ERROR: plugin registry request failed; check network or proxy settings and retry.",
        );
        let message = if network_error {
            network_hint.unwrap_or_default().to_string()
        } else if let Some(store_hint) = store_hint.as_deref() {
            store_hint.to_string()
        } else {
            pick_error_message(&last_output, hint)
        };
        // 批量安装失败时给本次选中的每个插件记一条错误（前端据此展示异常标记，
        // 可针对单个插件重试更新/卸载）
        for target in &targets {
            if let Err(e) = errors::record(app_handle, &target.id, "install", &message) {
                log::warn!("failed to record plugin error for {}: {e}", target.id);
            }
        }
        if let Some(network_hint) = network_hint {
            log::warn!("network failure detected during plugin install: {network_hint}");
            let _ = crate::bridge::events::emit(&window.clone(), crate::bridge::events::PreinstallLog(PreinstallLogPayload {
                    line: format!("[network] {network_hint}"),
                }));
            // network_hint 已带 NETWORK_ERROR: 前缀，直接返回避免双重前缀
            return Err(network_hint.to_string());
        }
        if let Some(hint) = hint {
            log::warn!("git transport failure detected during plugin install: {hint}");
            let _ = crate::bridge::events::emit(&window.clone(), crate::bridge::events::PreinstallLog(PreinstallLogPayload {
                    line: format!("[pnpm] {hint}"),
                }));
            return Err(format!(
                "PREINSTALL_FAILED: dsh plugin exited with code {exit_code} ({hint})"
            ));
        }
        // pnpm 因档案 node_modules 与当前 pnpm 的 store 布局不匹配而拒绝安装：
        // 报错正文里的两条 store 路径会被 pick_error_message 丢掉，这里补上可读
        // 指引，避免用户只看到「插件安装失败」。
        if let Some(store_hint) = store_hint {
            log::warn!("pnpm store incompatibility detected during plugin install: {store_hint}");
            let _ = crate::bridge::events::emit(&window.clone(), crate::bridge::events::PreinstallLog(PreinstallLogPayload {
                    line: format!("[pnpm] {store_hint}"),
                }));
            return Err(format!(
                "PREINSTALL_FAILED: dsh plugin exited with code {exit_code} ({store_hint})"
            ));
        }
        if pnpm_execution_failed(&last_attempt) {
            log::warn!(
                "pnpm execution failure detected during plugin install (exit code {exit_code})"
            );
            return Err(format!(
                "PREINSTALL_PNPM_EXECUTION_FAILED: dsh plugin exited with code {exit_code}{}",
                diagnostic_suffix(&detail)
            ));
        }
        let detail = pick_error_message(&last_output, None);
        return Err(format!(
            "PREINSTALL_FAILED: dsh plugin exited with code {exit_code}{}",
            diagnostic_suffix(&detail)
        ));
    }

    // 真正修复：核验本次安装是否真实落盘。pnpm 可能在 allowBuilds 阻断时仍以
    // exit 0 退出（假成功），若产物缺失则记录错误并返回 Err，让前端如实展示失败、
    // 允许重试，而不是误报「已安装」。已落盘的插件在上一步被核验并清除历史错误。
    verify_installed_products(ctx, app_handle, &targets, &last_output)?;

    // 产物级核验：包已落盘但声明入口（如 `lib/index.js`）未构建时，本次安装
    // 同样是假成功——cordis 加载器在下一次启动必然 ERR_MODULE_NOT_FOUND 崩溃
    // （见 [`ensure_plugin_entry_built`]）。就地补构建或如实报错，不让坏态
    // 静默进入下一次启动；包目录按预设的 `installed_name` 解析（scoped 插件
    // 与 id 不同名），失败跨插件聚合后一次性返回，前端可一并重试。
    let mut entry_errors = Vec::new();
    for target in &targets {
        let Some(name) = target.name.as_deref() else {
            continue;
        };
        let pkg_dir = profile_dir(app_handle, ctx.profile()).join("node_modules").join(name);
        if let Err(e) =
            ensure_plugin_entry_built(ctx, app_handle, &target.id, &pkg_dir, &envs, &window).await
        {
            if let Err(err) = errors::record(app_handle, &target.id, "install", &e) {
                log::warn!("failed to record plugin error for {}: {err}", target.id);
            }
            entry_errors.push(format!("{}: {e}", target.id));
        }
    }
    if !entry_errors.is_empty() {
        return Err(format!(
            "PREINSTALL_ENTRY_FAILED:\n{}",
            entry_errors.join("\n")
        ));
    }

    // 告知用户安装阶段结束；随后的服务重启由前端 continueAfterPreinstall 负责
    let _ = crate::bridge::events::emit(&window.clone(), crate::bridge::events::PreinstallLog(PreinstallLogPayload {
            line: format!("[harness] 已安装 {} 个插件", targets.len()),
        }));

    log::info!(
        "Preinstall plugins installed successfully: {:?}",
        targets.iter().map(|t| &t.id).collect::<Vec<_>>()
    );
    Ok(())
}

mod targets;
mod retry;
#[cfg(test)]
mod tests;

pub use targets::*;
pub use retry::*;
