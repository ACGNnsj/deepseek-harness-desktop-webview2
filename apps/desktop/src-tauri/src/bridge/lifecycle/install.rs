//! 依赖安装、自愈与并发安装互斥。

use crate::bridge::error::IpcError;
use super::update::version_order;
use crate::app_services::{AppServices, ensure_services};
use crate::config;
use crate::service::cli;
use crate::service::core;
use crate::service::download::{self, Installable, npm};
use crate::service::workflow;
use crate::AppHandle;

pub(super) fn preserve_installed_version(
    installed_version: Option<&str>,
    managed_version: Option<&str>,
    latest_version: Option<&str>,
) -> Option<String> {
    let latest = latest_version?;
    for candidate in [installed_version, managed_version] {
        if version_order(candidate, Some(latest)) == Some(std::cmp::Ordering::Greater) {
            return candidate.map(str::to_string);
        }
    }
    None
}

#[expect(
    clippy::too_many_arguments,
    reason = "the planner mirrors the inputs already available at the install decision sites; folding them into a struct would only add a mirror type"
)]
pub(super) fn plan_pkg_directory_install(
    dsh_files_ok: bool,
    installed_version: Option<&str>,
    managed_version: Option<&str>,
    latest_version: Option<&str>,
    latest_fetched: bool,
    active_slot_is_managed_npm: bool,
    active_slot_is_pkg_ready: bool,
    installed_version_has_pkg_release: bool,
) -> (Option<String>, bool) {
    let latest = latest_version.filter(|_| latest_fetched);
    if !dsh_files_ok {
        let Some(latest) = latest else {
            return match managed_version {
                Some(managed) if installed_version_has_pkg_release => {
                    (Some(managed.to_string()), true)
                }
                _ => (None, true),
            };
        };
        if let Some(newer) = preserve_installed_version(installed_version, managed_version, Some(latest)) {
            return if installed_version_has_pkg_release {
                (Some(newer), true)
            } else {
                (None, true)
            };
        }
        return (Some(latest.to_string()), true);
    }
    let Some(latest) = latest else {
        return (None, !dsh_files_ok);
    };
    if let Some(newer) = preserve_installed_version(installed_version, managed_version, Some(latest)) {
        let needs_repair = active_slot_is_managed_npm
            && dsh_files_ok
            && !active_slot_is_pkg_ready
            && installed_version_has_pkg_release;
        return if needs_repair {
            (Some(newer), true)
        } else {
            (None, false)
        };
    }
    let needs_repair =
        active_slot_is_managed_npm && dsh_files_ok && !active_slot_is_pkg_ready;
    let needs_update = !dsh_files_ok || installed_version != Some(latest);
    if needs_update || needs_repair {
        (Some(latest.to_string()), true)
    } else {
        (None, false)
    }
}

pub(super) fn can_defer_pkg_repair_failure(
    optional_pkg_repair: bool,
    failure: &workflow::InstallFailure,
) -> bool {
    optional_pkg_repair
        && !failure.committed
        && failure.previous_core_runnable
        && (!failure.service_was_running || failure.service_restored)
}

pub(super) fn resolve_installed_update(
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

pub(super) fn install_lock<R: tauri::Runtime>(
    app: &crate::AppHandle<R>,
) -> tauri::State<'_, AppServices> {
    ensure_services(app)
}
/// 安装失败后把状态从 Installing 复位，避免后续调用被“正在安装”卡死。
/// 仅在失败路径调用；成功路径保持原有状态语义（由前端随后 launch 续接）。
fn reset_install_status(
    ctx: &crate::service::workflow::instances::ProfileCtx,
    app_handle: &AppHandle,
) {
    workflow::status::set_status(ctx, workflow::status::Status::Stopped);
    workflow::status::emit_status(ctx, app_handle);
}

/// 按当前设置同步命令行集成（shim + PATH 注册）。
///
/// 安装/更新流程的收尾步骤，失败只记日志、不阻断主流程。
fn sync_cli_link(app_handle: &AppHandle) {
    // CLI shim 写入与核心切换/清理/迁移（core_transition）互斥：拿不到锁就跳过，
    // 下一次启动或安装收尾会补做（同步本身幂等）。
    // guard 必须绑名持有到函数结束——在 if 条件里探测的临时 guard 会在条件后立即释放。
    let Ok(_transition) = workflow::try_acquire_core_transition(&ensure_services(&
        app_handle).workflow) else {
        log::warn!("[install] cli link sync skipped: core transition in progress");
        return;
    };
    if let Err(e) = cli::sync_from_settings(app_handle) {
        log::warn!("cli link sync failed: {e}");
    }
}

/// 一键安装依赖（打包的 Harness 发行版 + pnpm + 私有 npm CLI）
///
/// 返回是否真正执行了安装/更新：`true` 表示本次调用落盘了运行时（前端
/// 需重启服务以加载新版本），`false` 表示未发生任何安装（已是最新、记录
/// 自愈，或 GitHub 限流无法校验完整性而保持本地安装——此时前端不应重启、
/// 也不应丢弃“有新版本”提示，而应提示稍后重试）。
///
/// 启动逻辑由前端显式调用 `launch_harness` 完成，避免重复拉起进程。
#[tauri::command]
#[specta::specta]
pub async fn install_dependencies(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<bool, IpcError> {
    crate::service::workflow::escape_inherited_redirection_guard(&app_handle)?;
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());

    // 并发/重入防护：使用独立互斥锁而非依赖 Status::Installing——
    // 失败路径会复位状态，若用状态判断则一次失败后所有后续调用都会被
    // “Installation process already running” 静默跳过直到重启应用。
    let services = install_lock(&app_handle);
    let Ok(_install_guard) = services.desktop.install_lock.try_lock() else {
        log::info!("Installation process already running, skipping");
        return Ok(false);
    };

    core::recover_interrupted_pkg_commits(&app_handle).await;
    // 以实际安装状态为准：本地安装与 GitHub 最新 release 的 commit hash
    // 不一致时，说明上游 pkg 有更新/修复，需要自动重新下载。
    let dsh_files_ok = download::Dsh.check_installed(&app_handle);
    let npm_ok = download::Npm.check_installed(&app_handle);
    // pnpm 是 dsh plugin 子命令的运行时依赖（v0.3.0 起随环境安装）；老版本
    // 升级后 `installed` 已为 true 会跳过环境安装，捆绑 pnpm 可能从未落盘，
    // 需一并纳入"已就绪"判定，缺失时由 workflow::install 按任务补齐。
    let pnpm_ok = download::Pnpm.check_installed(&app_handle);
    // Windows 空白环境还必须有可执行的 Git，才能安装 github:/git+ssh: 插件。
    // 非 Windows 返回 true，保持原有依赖集合不变。
    let git_ok = config::git_runtime_ready(&app_handle);

    // 依赖路径映射回写：系统已有合规版本记 `null`（使用系统环境），只有真正托管在
    // 本地的内核才记路径。幂等，且内容未变化时不落盘。
    // 落盘点与核心切换互斥（try 拿锁，拿不到本轮跳过、下次补做）；
    // workflow::install 的大落盘段在内部自带 transition 锁，不在此重复持有。
    match workflow::try_acquire_core_transition(&ensure_services(&app_handle).workflow) {
        Ok(_transition) => download::record_mappings(&app_handle),
        Err(_) => log::warn!("[install] record mappings skipped: core transition in progress"),
    }

    // 启动自愈捷径：记录显示未安装、但运行时文件已全部在盘。常见于桌面端自更新
    // 安装器强杀进程，或上次启动时核心文件短暂缺失被 workflow::start 复位
    // `installed`（一旦复位，此后每次启动都会走进安装分支）。此时直接补记
    // installed 收尾：不做联网核对、绝不整包重下——联网核对可能把「记录滞后」
    // 误判为真更新，而重下整目录在 Windows 上极易破坏 node_modules（历史 issue：
    // 重解压后启动报找不到 @deepseek-ai/dsh-client-ui-settings）。真更新一律由
    // 启动后的 check_dsh_update 提示用户手动安装，启动路径不该自行下载。
    if dsh_files_ok && npm_ok && pnpm_ok && git_ok {
        let setting = config::get_store_dat_setting(&app_handle);
        if !setting.installed {
            // 自愈补记落盘须与核心切换互斥；拿不到锁跳过补记（下次启动再补）。
            let Ok(_transition) = workflow::try_acquire_core_transition(&ensure_services(&
                app_handle).workflow) else {
                log::warn!("[install] heal skipped: core transition in progress");
                return Ok(false);
            };
            log::info!(
                "Runtime files already present although store says not installed, healing installed flag"
            );
            config::update_store_dat_setting(&app_handle, |setting| setting.installed = true);
            if let Err(e) = cli::sync_from_settings(&app_handle) {
                log::warn!("cli link sync failed: {e}");
            }
            return Ok(false);
        }
    }

    // 老版本升级后 installed 仍为 true，但可能缺少新版新增的 Windows Git 或 npm
    // 依赖。核心与 pnpm 就绪时直接走本地任务跳过 + 依赖补装，不查询 Harness
    // 最新版本，避免一次依赖自愈意外触发核心更新。
    if dsh_files_ok && pnpm_ok && (!npm_ok || !git_ok) {
        log::info!("Auxiliary dependency missing, provisioning without core update check");
        workflow::status::set_status(&ctx, workflow::status::Status::Installing);
        workflow::status::emit_status(&ctx, &app_handle);
        if let Err(e) = workflow::install(&ctx, &app_handle, None, None).await {
            log::error!("Auxiliary dependency installation failed, resetting status: {e}");
            reset_install_status(&ctx, &app_handle);
            return Err(e.message.into());
        }
        sync_cli_link(&app_handle);
        return Ok(false);
    }

    let installed_version = dsh_files_ok
        .then(|| core::installed_core_version(&app_handle))
        .flatten();
    // 核心文件缺失时（被删或首次安装），记录里的 tag 不代表盘上还有那份安装，
    // 不能拿它参与「已装更高版本」的判断，否则会跳过缺失核心的修复。
    let managed_version = dsh_files_ok
        .then(|| {
            core::app_core_version(
                &ensure_services(&app_handle).caches,
                &config::get_dsh_install_path(&app_handle),
                config::get_dsh_pkg_tag(&app_handle).as_deref(),
            )
            .or_else(|| config::get_dsh_version(&app_handle))
        })
        .flatten();
    let core_asar = config::get_store_dat_setting(&app_handle).core_asar;
    let (dsh_latest, dsh_version, dsh_need_install) = if core_asar {
        let dsh_latest = download::fetch_latest_dsh_pkg_info(&app_handle).await;
        // 已装核心高于最新稳定版（用户主动装了预览版/更高版本）时保持本地安装：
        // 自动流程不做降级，用户想要更低的版本请自己到核心面板切换。
        let latest_version = dsh_latest
            .as_ref()
            .ok()
            .and_then(|latest| download::parse_version_from_tag(&latest.tag));
        let preserve_installed = preserve_installed_version(
            installed_version.as_deref(),
            managed_version.as_deref(),
            latest_version.as_deref(),
        );
        let dsh_latest = if preserve_installed.is_some() {
            log::info!(
                "Keeping installed dsh version: {}",
                preserve_installed
                    .as_deref()
                    .or(installed_version.as_deref())
                    .unwrap_or_default()
            );
            None
        } else {
            Some(dsh_latest)
        };
        // 已安装文件在盘时，用 resolve_update 甄别「记录滞后」与「真更新」：
        // 记录滞后（HealUpToDate）只修正 store 记录、绝不整包重下。
        let need = match dsh_latest.as_ref() {
            None => false,
            Some(Ok(latest)) if dsh_files_ok => {
                let record_commit = config::get_dsh_pkg_commit(&app_handle);
                let record_tag = config::get_dsh_pkg_tag(&app_handle);
                let local_active = core::active_source(&app_handle) == core::CoreSource::Local;
                // 老记录没有 tag，反查 pkg 仓库 tags 列表确认记录对应的发布版本；
                // 反查失败时由 resolve_update 回退到“以实际文件为准”的保守分支
                let legacy_tags = if record_tag.is_none() && !local_active {
                    download::fetch_dsh_pkg_tags(&app_handle).await.unwrap_or_default()
                } else {
                    Vec::new()
                };
                // 本地核心生效时安装只会覆盖托管目录：判定必须针对托管安装，而不是
                // 活动的本地版本，否则「本地旧、托管已新」会被误判为可更新并重复安装。
                let update_version = if local_active {
                    managed_version.as_deref().or(installed_version.as_deref())
                } else {
                    installed_version.as_deref()
                };
                match resolve_installed_update(
                    local_active,
                    record_commit.as_deref(),
                    record_tag.as_deref(),
                    update_version,
                    latest,
                    &legacy_tags,
                ) {
                    download::UpdateCheck::UpToDate | download::UpdateCheck::HealUpToDate => {
                        if !local_active
                            && (record_tag.as_deref() != Some(latest.tag.as_str())
                                || record_commit.as_deref() != Some(latest.commit.as_str()))
                        {
                            log::info!(
                                "Installed Harness files already at latest release, healing stale record: {} ({})",
                                latest.tag,
                                latest.commit
                            );
                            config::set_dsh_pkg_identity(
                                &app_handle,
                                latest.commit.clone(),
                                latest.tag.clone(),
                            );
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
            // 核心文件缺失（首次安装或目录被清空）→ 需要安装
            Some(Ok(_)) => true,
            Some(Err(e)) => {
                log::warn!(
                    "Failed to check latest dsh release info, keeping local install: {}",
                    e
                );
                !dsh_files_ok
            }
        };
        (dsh_latest, None, need)
    } else if core::directory_core_uses_pkg() {
        let latest = download::fetch_latest_dsh_pkg_info(&app_handle).await;
        let latest_fetched = latest.is_ok();
        if let Err(error) = &latest {
            log::warn!("Failed to check the latest dsh pkg directory release: {error}");
        }
        let latest_version = latest
            .as_ref()
            .ok()
            .and_then(|info| download::parse_version_from_tag(&info.tag));
        let active_slot_is_managed = core::active_is_managed_npm_directory(&app_handle);
        let active_slot_is_pkg_ready = active_slot_is_managed
            && core::is_pkg_directory_slot(&config::dependencies::active_root(
                &app_handle,
                config::dependencies::DEP_DSH,
            ));
        let high_version = preserve_installed_version(
            installed_version.as_deref(),
            managed_version.as_deref(),
            latest_version.as_deref(),
        );
        let repair_release_version = if !dsh_files_ok {
            high_version
                .clone()
                .or_else(|| latest_version.is_none().then(|| managed_version.clone()).flatten())
        } else {
            None
        };
        let release_lookup = repair_release_version.as_deref().or_else(|| {
            (active_slot_is_managed
                && dsh_files_ok
                && !active_slot_is_pkg_ready
                && installed_version.is_some()
                && installed_version.as_deref() != latest_version.as_deref())
            .then(|| installed_version.as_deref())
            .flatten()
        });
        let installed_has_pkg_release = if let Some(version) = release_lookup {
            core::pkg_release_tag_for_version(&app_handle, version)
                .await
                .ok()
                .flatten()
                .is_some()
        } else {
            installed_version.is_some()
                && installed_version.as_deref() == latest_version.as_deref()
        };
        if let Some(version) = &high_version {
            if active_slot_is_managed && !active_slot_is_pkg_ready && !installed_has_pkg_release {
                log::warn!(
                    "Installed directory core {version} has no published deepseek-harness-pkg 0.3 release yet; keeping it until the pkg directory payload is published"
                );
            } else {
                log::info!(
                    "Keeping installed dsh version above the latest pkg release: {version}"
                );
            }
        }
        let (target, need) = plan_pkg_directory_install(
            dsh_files_ok,
            installed_version.as_deref(),
            managed_version.as_deref(),
            latest_version.as_deref(),
            latest_fetched,
            active_slot_is_managed,
            active_slot_is_pkg_ready,
            installed_has_pkg_release,
        );
        if need && target.is_none() {
            let version = high_version
                .as_deref()
                .or(managed_version.as_deref())
                .unwrap_or("<unknown>");
            return Err(format!(
                "CORE_REPAIR_UNAVAILABLE: installed directory core {version} is damaged or incomplete and no published deepseek-harness-pkg 0.3 release can repair it; refusing to mark installed or downgrade automatically"
            ).into());
        }
        (None, target, need)
    } else {
        let latest = npm::fetch_latest(&app_handle).await;
        let latest_version = latest.as_ref().ok().cloned().flatten();
        // 本地核心生效时安装只会覆盖 npm 托管目录：用托管版本判定，避免反复重装。
        let local_active = core::active_source(&app_handle) == core::CoreSource::Local;
        let update_version = if local_active {
            managed_version.as_deref().or(installed_version.as_deref())
        } else {
            installed_version.as_deref()
        };
        let preserve_installed =
            version_order(update_version, latest_version.as_deref())
                == Some(std::cmp::Ordering::Greater);
        if preserve_installed {
            log::info!(
                "Keeping installed dsh version above the latest npm release: {}",
                update_version.unwrap_or_default()
            );
        }
        let target = (!preserve_installed).then(|| latest_version.clone()).flatten();
        let need = if preserve_installed {
            false
        } else {
            match (&latest, &target) {
                (Err(error), _) if dsh_files_ok => {
                    log::warn!(
                        "Failed to check the latest dsh version, keeping local install: {error}"
                    );
                    false
                }
                (Err(_), _) => true,
                (_, Some(version)) if dsh_files_ok => {
                    update_version != Some(version.as_str())
                }
                (_, Some(_)) => true,
                _ => !dsh_files_ok,
            }
        };
        (None, target, need)
    };
    if !dsh_need_install && npm_ok && pnpm_ok && git_ok {
        log::info!("Dependencies already installed and up to date, skipping installation");
        if !config::get_store_dat_setting(&app_handle).installed {
            config::update_store_dat_setting(&app_handle, |setting| setting.installed = true);
        }
        sync_cli_link(&app_handle);
        return Ok(false);
    }

    log::info!("Dependencies missing or outdated, starting installation process");
    workflow::status::set_status(&ctx, workflow::status::Status::Installing);
    workflow::status::emit_status(&ctx, &app_handle);
    // 返回 dsh 是否真正落盘更新：仅重装 npm/pnpm/Git 或全部任务被跳过（例如
    // 版本相同仅记录滞后）时为 false，前端据此决定是否重启页面/保留更新提示。
    // 已装核心高于最新稳定版时上面已把安装目标清空，workflow 不会把它当过期降级。
    let active_managed_npm = core::active_is_managed_npm_directory(&app_handle);
    let active_slot_is_pkg = active_managed_npm
        && core::is_pkg_directory_slot(&config::dependencies::active_root(
            &app_handle,
            config::dependencies::DEP_DSH,
        ));
    let optional_pkg_repair = !core_asar
        && core::directory_core_uses_pkg()
        && dsh_files_ok
        && npm_ok
        && pnpm_ok
        && git_ok
        && dsh_need_install
        && dsh_version.is_some()
        && active_managed_npm
        && !active_slot_is_pkg;
    let install_target = dsh_latest.and_then(Result::ok);
    let updated = match workflow::install(&ctx, &app_handle, install_target, dsh_version).await {
        Ok(updated) => updated,
        Err(failure) => {
            let deferred_repair = can_defer_pkg_repair_failure(optional_pkg_repair, &failure);
            if failure.service_restored {
                workflow::status::set_status(&ctx, workflow::status::Status::Running);
                workflow::status::emit_status(&ctx, &app_handle);
            } else {
                // 安装失败且没有已恢复的运行中服务时复位状态，避免后续
                // install_dependencies 命中“正在安装/启动”被静默跳过。
                reset_install_status(&ctx, &app_handle);
            }
            if deferred_repair {
                log::warn!(
                    "CORE_PKG_REPAIR_DEFERRED: optional Linux pkg directory repair failed, keeping intact legacy core: {}",
                    failure.message
                );
                return Ok(false);
            }
            log::error!("Installation failed, resetting status: {}", failure.message);
            return Err(failure.message.into());
        }
    };
    log::debug!("Installation completed, marked as installed");
    config::update_store_dat_setting(&app_handle, |setting| setting.installed = true);
    sync_cli_link(&app_handle);
    Ok(updated)
}
