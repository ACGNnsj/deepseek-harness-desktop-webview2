    // 老版本升级后 installed 仍为 true，但可能缺少新版新增的 Windows Git 或 Node
    // 运行时依赖。核心与 pnpm 就绪时直接走本地任务跳过 + 依赖补装，不查询 Harness
    // 最新版本，避免一次依赖自愈意外触发核心更新。
    if dsh_files_ok && pnpm_ok && (!node_ok || !git_ok) {
        log::info!("Auxiliary dependency missing, provisioning without core update check");
        workflow::status::set_status(workflow::status::Status::Installing);
        workflow::status::emit_status(&app_handle);
        if let Err(e) = workflow::install(&app_handle, None).await {
            log::error!("Auxiliary dependency installation failed, resetting status: {e}");
            reset_install_status(&app_handle);
            return Err(e);
        }
        sync_cli_link(&app_handle);
        return Ok(false);
    }

    // 安装目标一律跟随 pkg 仓库的最新稳定发行版（推荐版本策略已废弃）。
    // `fetch_latest_dsh_pkg_info` 内部已排除预览版（Pre-release label 或 tag 命名），
    // 并保证资产 URL 与摘要来自同一个 tag。
    let installed_version = dsh_files_ok
        .then(|| installed_dsh_version(&app_handle))
        .flatten();
    let dsh_latest = download::fetch_latest_dsh_pkg_info(&app_handle).await;
    // 已装核心高于最新稳定版（用户主动装了预览版/更高版本）时保持本地安装：
    // 自动流程不做降级，用户想要更低的版本请自己到核心面板切换。
    let latest_version = dsh_latest
        .as_ref()
        .ok()
        .and_then(|latest| download::parse_version_from_tag(&latest.tag));
    let preserve_installed =
        version_order(installed_version.as_deref(), latest_version.as_deref())
            == Some(std::cmp::Ordering::Greater);
    let dsh_latest = if preserve_installed {
        log::info!(
            "Keeping installed dsh version above the latest stable release: {}",
            installed_version.as_deref().unwrap_or_default()
        );
        None
    } else {
        Some(dsh_latest)
    };

    // 已安装文件在盘时，用 resolve_update 甄别「记录滞后」与「真更新」：
    // 记录滞后（HealUpToDate）只修正 store 记录、绝不整包重下。否则会把一个
    // 可用的 node_modules 整目录删除重解压，Windows 上原生模块 DLL 锁/重解压
    // 很容易留下破损安装，导致启动报找不到 @deepseek-ai/dsh-client-ui-settings
    // 或 HARNESS_NOT_FOUND。仅在真更新（UpdateAvailable）时才允许重新下载。
    let dsh_need_install = match dsh_latest.as_ref() {
        None => false,
        Some(Ok(latest)) if dsh_files_ok => {
            let record_commit = config::get_dsh_pkg_commit(&app_handle);
            let record_tag = config::get_dsh_pkg_tag(&app_handle);
            // 老记录没有 tag，反查 pkg 仓库 tags 列表确认记录对应的发布版本；
            // 反查失败时由 resolve_update 回退到“以实际文件为准”的保守分支
            let legacy_tags = if record_tag.is_none() {
                download::fetch_dsh_pkg_tags(&app_handle).await.unwrap_or_default()
            } else {
                Vec::new()
            };
            match download::resolve_update(
                record_commit.as_deref(),
                record_tag.as_deref(),
                installed_version.as_deref(),
                latest,
                &legacy_tags,
            ) {
                // 安装文件已是最新 release，只是记录滞后：修正记录后下次
                // 启动直接走 commit 快速比对，不再误判、也绝不整包重下。
                // tag 记录同时是核心面板判定 release 身份的唯一依据（就地安装的
                // 副本没有槽位目录）：缺 tag 会让它把已下载的核心当成没下载过，并
                // 吞掉核心更新提示（issue #790），所以 commit 相符也要补齐 tag。
                download::UpdateCheck::UpToDate | download::UpdateCheck::HealUpToDate => {
                    if record_tag.as_deref() != Some(latest.tag.as_str())
                        || record_commit.as_deref() != Some(latest.commit.as_str())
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
                    // 有新版但 GitHub API 限流拿不到可信源码摘要时，不自动整包重下
                    // （无法校验完整性，Windows 上重解压还易损坏 node_modules）。
                    // 保持本地安装，更新提示由启动后的 check_dsh_update 给出，稍后可重试。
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
            // 网络不可用或 GitHub API 限流时保留本地安装，不阻塞启动
            log::warn!(
                "Failed to check latest dsh release info, keeping local install: {}",
                e
            );
            !dsh_files_ok
        }
    };

    if !dsh_need_install && npm_ok && pnpm_ok && git_ok {
        log::info!("Dependencies already installed and up to date, skipping installation");
        let mut setting = config::get_store_dat_setting(&app_handle);
        if !setting.installed {
            setting.installed = true;
            config::set_store_dat_setting(&app_handle, setting);
        }
        sync_cli_link(&app_handle);
        return Ok(false);
    }

    log::info!("Dependencies missing or outdated, starting installation process");
    workflow::status::set_status(workflow::status::Status::Installing);
    workflow::status::emit_status(&app_handle);
    // 返回 dsh 是否真正落盘更新：仅重装 npm/pnpm/Git 或全部任务被跳过（例如
    // 版本相同仅记录滞后）时为 false，前端据此决定是否重启页面/保留更新提示。
    // 已装核心高于最新稳定版时上面已把安装目标清空，workflow 不会把它当过期降级。
    let install_target = dsh_latest.and_then(Result::ok);
    let updated = match workflow::install(&app_handle, install_target).await {
        Ok(updated) => updated,
        Err(e) => {
            // 安装失败把状态复位，避免后续 install_dependencies 命中
            // “正在安装”被静默跳过（否则必须重启应用才能重试）
            log::error!("Installation failed, resetting status: {e}");
            reset_install_status(&app_handle);
            return Err(e);
        }
    };
    log::debug!("Installation completed, marked as installed");
    let mut setting = config::get_store_dat_setting(&app_handle);
    setting.installed = true;
    config::set_store_dat_setting(&app_handle, setting);
    sync_cli_link(&app_handle);
    Ok(updated)

    }).await
}

/// 静默检查是否有新版 Harness 可用（只查不装，供进入页面后后台调用）。
///
/// 判定只看「正在用的核心」：最新 release 高于它才提示。历史下载槽位不参与
/// 抑制——旧实现把槽位也算「已装」，用户下载过一次新版（哪怕没切换、或切换
/// 失败留下残槽）更新提示就被永久吞掉，只能自己去核心面板手动下载。
#[tauri::command]
pub async fn check_dsh_update(
    app_handle: AppHandle,
) -> Result<Option<download::LatestDshPkg>, String> {
    if !download::Dsh.check_installed(&app_handle) {
        return Ok(None);
    }

    let preview_active = active_is_preview_core(&app_handle);
    let active = active_dsh_version(&app_handle);
    let latest = match download::fetch_latest_dsh_pkg_info(&app_handle).await {
        Ok(latest) => latest,
        Err(e) => {
            log::warn!(
                "DSH_UPDATE_CHECK_FAILED: cannot resolve the latest dsh release while running {}: {e}",
                active.as_deref().unwrap_or_default()
            );
            return Err(e);
        }
    };

    match update_prompt(
        preview_active,
        download::parse_version_from_tag(&latest.tag).as_deref(),
        active.as_deref(),
    ) {
        UpdatePrompt::Available => {
            log::info!(
                "DSH_UPDATE_AVAILABLE: latest {} outranks the active core {}",
                latest.tag,
                active.as_deref().unwrap_or_default()
            );
            Ok(Some(latest))
        }
        UpdatePrompt::NotNewer => {
            log::info!(
                "Suppressing dsh update because latest {} does not outrank the active core {}",
                latest.tag,
                active.as_deref().unwrap_or_default()
            );
            Ok(None)
        }
        UpdatePrompt::PreviewActive => {
            log::info!("Suppressing dsh update because a preview core is active");
            Ok(None)
        }
    }
}

/// 更新提示的判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpdatePrompt {
    /// 正在用的就是预览版：不提示，也绝不覆盖用户的主动选择。
    PreviewActive,
    /// 最新 release 不高于正在用的核心（已是最新或更旧）：不提示。
    NotNewer,
    /// 有高于在用核心的 release：提示。
    Available,
}

/// 是否提示有新版核心可用。
///
/// 只看正在用的核心版本，**不看磁盘上还有哪些槽位**：历史上「最新版本已在某个
/// 已装槽位里」曾被当成「无需提示」，于是一次未切换的下载、或切换失败留下的残槽
/// 就把提示永久静音，用户只能自己去核心面板手动下载。槽位只影响「要不要重新
/// 下载」，不影响「有没有新版」这个事实。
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

/// 当前运行的核心是否是用户主动选择的预览版（alpha/beta/preview）。
///
/// 预览版可能高于最新稳定 release，但不能把用户的选择降级成更旧的 rc：此时
/// 既不提示、也不许自动更新覆盖它。必须同时确认生效的是托管核心——本地核心
/// 生效时 store 里的 tag 属于上一次下载，拿它判定会把本地核心也一起静音。
fn active_is_preview_core(app_handle: &AppHandle) -> bool {
    core::active_source(app_handle) == core::CoreSource::App
        && config::get_dsh_pkg_tag(app_handle)
            .as_deref()
            .is_some_and(download::is_preview_tag)
}

/// 启动 Harness 服务
#[tauri::command]
pub async fn launch_harness(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<(), String> {
    let profile = crate::service::workflow::instances::window_profile(&app_handle, window.label());
    crate::service::workflow::instances::scope(profile, async move {
        workflow::launch(app_handle).await
    })
    .await
}

/// 停止 Harness 服务
#[tauri::command]
pub async fn shutdown_harness(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<(), String> {
    let profile = crate::service::workflow::instances::window_profile(&app_handle, window.label());
    crate::service::workflow::instances::scope(
        profile,
        async move { workflow::stop(app_handle).await },
    )
    .await
}

/// 重启 Harness 服务
#[tauri::command]
pub async fn restart_harness(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<(), String> {
    let profile = crate::service::workflow::instances::window_profile(&app_handle, window.label());
    crate::service::workflow::instances::scope(profile, async move {
        workflow::restart(app_handle).await
    })
    .await
}

/// 隔离解析失败的补丁层：当前档案层 + home 层（错误页「隔离损坏的补丁文件」入口）。
///
/// 补丁文件只改名保存（`.broken-<时间戳>`），内容原样保留，用户修好语法后改回原名
/// 即可恢复；不切档案、不动插件。只要有损坏层没能移走就返回错误，前端不重启——否则
/// 会立刻回到同一个解析失败。
#[tauri::command]
pub async fn quarantine_broken_patch_layers(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<crate::service::plugin::PatchQuarantineReport, String> {
    let profile = crate::service::workflow::instances::window_profile(&app_handle, window.label());
    crate::service::workflow::instances::scope(profile, async move {
        let report = crate::service::plugin::quarantine_active_patch_layers(&app_handle);
        if report.has_failures() {
            return Err(crate::service::plugin::quarantine_failure_message(&report));
        }
        Ok(report)
    })
    .await
}

/// 移除补丁层里解析不到包的 `insert` 条目（错误页「移除悬空条目」入口）。
///
/// 与 [`quarantine_broken_patch_layers`] 的区别：语法错误只能整层隔离，悬空条目
/// 可以精确定位——只剥离判定为悬空的 insert 项，同一条目里的其它 insert、其它
/// 条目与其它配置原样保留。用户手写的补丁层绝不无声丢失：改写前先复制成
/// `<原名>.bak-<时间戳>` 备份，备份路径回传前端提示。
///
/// 判定规则与启动前预检完全一致（见 `service::plugin::patch_entries`），因此本命令
/// 移除的正是预检报出的那批条目；没有可移除项时返回空报告，前端照常重启。
#[tauri::command]
pub async fn strip_unresolved_patch_entries(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<crate::service::plugin::PatchEntryStripReport, String> {
    let profile = crate::service::workflow::instances::window_profile(&app_handle, window.label());
    crate::service::workflow::instances::scope(profile, async move {
        crate::service::plugin::strip_active_unresolved_entries(&app_handle)
    })
    .await
}

/// 获取当前 Harness 服务状态
#[tauri::command]
pub fn get_dsh_status(
    app_handle: AppHandle,
    window: crate::Window,
) -> workflow::status::Status {
    let profile = workflow::instances::window_profile(&app_handle, window.label());
    workflow::instances::scope_sync(profile, workflow::status::get_status)
}

/// 运行时文件是否已全部在盘（Dsh / pnpm / npm；Windows 还要求 Git 可用，
/// 纯本地检查、无网络）。
///
/// 判定条件与 `install_dependencies` 的「启动自愈」捷径完全一致：桌面端自更新
/// （MSI 强杀进程）后 store 可能被复位或损坏显示「未安装」，但运行时文件其实
/// 已就绪——此时前端跳过安装/下载界面，交给 install_dependencies 内部自愈
/// 补记 installed 后直接启动，避免自动重开时闪现误导用户的安装界面。
#[tauri::command]
pub fn runtime_ready(app_handle: AppHandle) -> bool {
    download::Dsh.check_installed(&app_handle)
        && download::Npm.check_installed(&app_handle)
        && download::Pnpm.check_installed(&app_handle)
        && config::git_runtime_ready(&app_handle)
}

#[cfg(test)]
mod tests {
    use super::{install_lock, is_update_suppressed, version_order};
    use std::cmp::Ordering;

    #[test]
    fn older_latest_release_does_not_outrank_active_core() {
        // 症状回归：pkg 仓库的「Current latest」可能指向更旧的 release
        // （dsh-0.1.7-rc.2），而当前运行的核心已是更高的 0.2.0-rc.1，
        // 此时 latest 不构成更新，不得提示（更不能引导用户降级）。
        assert!(is_update_suppressed(Some("0.1.7-rc.2"), Some("0.2.0-rc.1")));
        assert!(is_update_suppressed(Some("0.2.0-rc.1"), Some("0.2.0-rc.1")));
        // 真正更高的 release 仍须提示
        assert!(!is_update_suppressed(
            Some("0.2.0-rc.1"),
            Some("0.1.7-rc.2")
        ));
        // 同一版本的 rc 序号按语义化比较，不是字符串序
        assert_eq!(
            version_order(Some("0.1.7-rc.10"), Some("0.1.7-rc.9")),
            Some(Ordering::Greater)
        );
        // 版本无从比较时不得据此静音更新提示
        assert!(!is_update_suppressed(None, Some("0.2.0-rc.1")));
        assert!(!is_update_suppressed(Some("0.2.0-rc.1"), None));
        assert!(!is_update_suppressed(
            Some("not-a-version"),
            Some("0.2.0-rc.1")
        ));
    }

    #[test]
    fn install_lock_is_exclusive_while_held() {
        let lock = install_lock();
        // 首持获得锁
        let guard = lock.try_lock();
        assert!(guard.is_ok());
        // 未释放前再次 try_lock 应失败，排除并发/重入（这正是替换 Status::Installing 守卫的目的）
        assert!(lock.try_lock().is_err());
        // 释放后可重新获取
        drop(guard);
        assert!(lock.try_lock().is_ok());
    }

    #[test]
    fn update_prompt_only_compares_the_active_core() {
        use super::UpdatePrompt;
        let prompt =
            |latest: &str, active: Option<&str>| super::update_prompt(false, Some(latest), active);
        // 「曾经下载过」不再参与判定：判定函数根本拿不到槽位列表，只要正在用的
        // 核心更旧就必须提示（症状：下载过新版但没切换 → 提示被永久吞掉）
        assert_eq!(
            prompt("0.2.2-rc.3", Some("0.2.2-rc.1")),
            UpdatePrompt::Available
        );
        assert_eq!(
            prompt("0.2.2-rc.1", Some("0.2.2-rc.1")),
            UpdatePrompt::NotNewer
        );
        assert_eq!(
            prompt("0.1.7-rc.2", Some("0.2.0-rc.1")),
            UpdatePrompt::NotNewer
        );
        // 版本无法比较（核心尚未安装/清单读不到）时宁可提示，也不静音
        assert_eq!(prompt("0.2.2-rc.3", None), UpdatePrompt::Available);
        assert_eq!(
            super::update_prompt(true, Some("0.2.2-rc.3"), Some("0.2.2-rc.1")),
            UpdatePrompt::PreviewActive
        );
    }

    #[test]
    fn newer_installed_dsh_is_preserved_from_stable_downgrade() {
        let preserve = |installed: &str, latest: &str| {
            version_order(Some(installed), Some(latest)) == Some(Ordering::Greater)
        };
        assert!(preserve("0.1.1-rc.3", "0.1.1-rc.2"));
        assert!(!preserve("0.1.1-rc.2", "0.1.1-rc.2"));
        assert!(!preserve("0.1.1-rc.1", "0.1.1-rc.2"));
    }
}
