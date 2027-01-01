use super::*;

/// 停止并清扫旧核心进程，确保核心来源变更时不会继续使用旧入口。
pub(super) async fn stop_harness_for_core_switch(
    ctx: &workflow::instances::ProfileCtx,
    app_handle: &AppHandle,
) -> Result<(), String> {
    ctx.require_exclusive()?;
    if workflow::has_owned_process(ctx) {
        workflow::stop(ctx, app_handle.clone())
        .await?;
    }
    let handle = app_handle.clone();
    tauri::async_runtime::spawn_blocking(move || {
        workflow::terminate_stale_harness_processes(&handle)
    })
    .await
    .map_err(|e| format!("CORE_SWITCH_STOP_FAILED: {e}"))??;
    Ok(())
}

/// 切换活动核心（持久化 + 预打包版本目录互换；服务重启由前端负责）。
///
/// `id` 取值：`local` | `app`（无 tag 记录的旧激活行）| `app-bundled`（随包内核）| `app-<tag>`。
pub async fn set_active(
    ctx: &workflow::instances::ProfileCtx,
    app_handle: &AppHandle,
    id: &str,
) -> Result<HarnessCore, String> {
    let transition_guard = if id == "app" || id == BUNDLED_CORE_ID || id == "local" {
        Some(workflow::acquire_core_transition(&ensure_services(&app_handle).workflow).await?)
    } else {
        None
    };
    if id == "local" {
        let Some(core) = local_core(app_handle) else {
            return Err("CORE_LOCAL_NOT_FOUND: no usable local core detected; install @deepseek-ai/dsh globally with npm or pnpm, then refresh the core list".to_string());
        };
        // 低于最低支持版本的本地核心无法加载随包插件（issue #596）：显式切换同样
        // 拒绝并给出可操作提示，而不是让用户切过去再撞一次启动失败。
        let baseline = config::manifest::minimum_dsh_version(app_handle);
        if !core_supports_bundled_plugins(&core.version, baseline.as_deref()) {
            let minimum = baseline
                .or_else(config::manifest::minimum_dsh_version_bundled)
                .unwrap_or_else(|| "<unset>".to_string());
            return Err(format!(
                "CORE_LOCAL_UNSUPPORTED: local dsh {} is outside the supported {} core series (minimum {}); install a supported version with npm or select an asar core in Settings > Core",
                core.version,
                crate::service::core::supported_core_series(),
                minimum,
            ));
        }
        stop_harness_for_core_switch(ctx, app_handle).await?;
        record_local_core_active(app_handle);
    } else if id == BUNDLED_CORE_ID {
        // 切回随包内核：它始终在安装目录里，只需把 dsh 依赖根指回去。
        let Some(bundled) = config::dependencies::bundled_core_dir(app_handle) else {
            return Err("CORE_BUNDLED_NOT_FOUND: this install ships no bundled core".to_string());
        };
        if !config::core_entry_exists(&ensure_services(app_handle).caches.catalogs,
            &config::dsh_binary_at(&bundled, app_handle)) {
            return Err("CORE_BUNDLED_NOT_FOUND: bundled core files are missing".to_string());
        }
        ensure_app_core_supported(&ensure_services(app_handle).caches, 
            &bundled,
            None,
            config::manifest::minimum_dsh_version(app_handle).as_deref(),
        )?;
        stop_harness_for_core_switch(ctx, app_handle).await?;
        config::update_store_dat_setting(app_handle, |setting| {
            setting.active_core = Some(CoreSource::App.as_str().to_string());
            setting.dsh_pkg_tag = None;
            setting.dsh_pkg_commit = None;
            setting.dsh_core_version = None;
        });
        config::dependencies::record(app_handle, config::dependencies::DEP_DSH, Some(bundled));
    } else if id == "app" {
        ensure_app_core_supported(&ensure_services(app_handle).caches, 
            &config::get_dsh_install_path(app_handle),
            None,
            config::manifest::minimum_dsh_version(app_handle).as_deref(),
        )?;
        if !config::core_entry_exists(&ensure_services(app_handle).caches.catalogs,
            &config::get_dsh_binary_path(app_handle)) {
            return Err("CORE_APP_NOT_FOUND: bundled core is not installed".to_string());
        }
        stop_harness_for_core_switch(ctx, app_handle).await?;
        config::update_store_dat_setting(app_handle, |setting| {
            setting.active_core = Some(CoreSource::App.as_str().to_string());
        });
        config::dependencies::record(
            app_handle,
            config::dependencies::DEP_DSH,
            Some(config::get_dsh_install_path(app_handle)),
        );
    } else if id.starts_with("app-retired-") {
        return Err(
            "CORE_VERSION_LEGACY_DIRECTORY: retired directory cores cannot be activated"
                .to_string(),
        );
    } else if let Some(tag) = id.strip_prefix("app-") {
        switch_app_version(ctx, app_handle, tag).await?;
    } else {
        return Err(format!("CORE_INVALID_ID: {id}"));
    }
    // 先释放切换锁再构造回包：重启流程要拿同一把锁与启动串行化，而回包已是纯本地
    // 构造（`list_local`），不必也不该在锁内多做一步。
    drop(transition_guard);

    // 回包只用本地列表构造，不再调用联网的 `list()`：核心切换是本地操作，为拿一个
    // 返回行等一轮 GitHub 往返会让「切换核心」白等数秒（离线更久）。
    list_local(app_handle)
        .into_iter()
        .find(|c| c.active)
        .ok_or_else(|| "CORE_NOT_FOUND: active core disappeared after switch".to_string())
}

pub(super) async fn rename_active_with_resweep(
    app_handle: &AppHandle,
    active_dir: &Path,
    backup_dir: &Path,
) -> Result<(), std::io::Error> {
    const SWEEP_ROUNDS: u32 = 2;
    for round in 1..=SWEEP_ROUNDS {
        let from = active_dir.to_path_buf();
        let to = backup_dir.to_path_buf();
        let rename_result =
            tauri::async_runtime::spawn_blocking(move || std::fs::rename(from, to))
                .await
                .map_err(std::io::Error::other)?;
        let Err(e) = rename_result else {
            return Ok(());
        };
        log::warn!("core dir locked (round {round}/{SWEEP_ROUNDS}), sweeping again: {e}");
        let handle = app_handle.clone();
        tauri::async_runtime::spawn_blocking(move || {
            workflow::terminate_stale_harness_processes(&handle)
        })
        .await
        .map_err(std::io::Error::other)?
        .map_err(std::io::Error::other)?;
    }
    download::rename_with_retry(active_dir, backup_dir).await
}

pub(super) fn active_asar_in_place<R: tauri::Runtime>(app_handle: &AppHandle<R>, slot: &str) -> bool {
    let active_dir = dependencies_dir(app_handle).join("dsh");
    config::get_store_dat_setting(app_handle).dsh_pkg_tag.as_deref() == Some(slot)
        && config::core_entry_exists(&ensure_services(app_handle).caches.catalogs,
            &config::dsh_binary_at(&active_dir, app_handle))
        && trusted_release_version(Some(slot),
            read_manifest_dsh_version(&ensure_services(app_handle).caches.catalogs,
                &active_dir).as_deref())
            .is_some()
}

pub(super) async fn switch_app_version(
    ctx: &workflow::instances::ProfileCtx,
    app_handle: &AppHandle,
    slot: &str,
) -> Result<(), String> {
    let _transition_guard = workflow::acquire_core_transition(&ensure_services(&
        app_handle).workflow).await?;
    ctx.require_exclusive()?;
    fs_guard::validate_id(slot)?;

    let active_asar_dir = dependencies_dir(app_handle).join("dsh");
    if active_asar_in_place(app_handle, slot) {
        return switch_asar_version(ctx, app_handle, slot, &active_asar_dir).await;
    }

    if let Some(target_dir) = existing_slot_dir(app_handle, slot) {
        if !installed_asar_slot(&target_dir, app_handle) {
            return Err(format!("CORE_VERSION_NOT_DOWNLOADED: {slot}"));
        }
        return switch_asar_version(ctx, app_handle, slot, &target_dir).await;
    }
    let Some(target_dir) = existing_npm_slot_dir(app_handle, slot) else {
        return Err(format!("CORE_VERSION_NOT_DOWNLOADED: {slot}"));
    };
    if !installed_npm_slot(&target_dir, app_handle) {
        return Err(format!("CORE_VERSION_NOT_DOWNLOADED: {slot}"));
    }
    let target_version = read_manifest_dsh_version(&ensure_services(app_handle).caches.catalogs,
        &target_dir).unwrap_or_else(|| slot.to_string());
    ensure_app_core_supported(&ensure_services(app_handle).caches, 
        &target_dir,
        Some(target_version.as_str()),
        config::manifest::minimum_dsh_version(app_handle).as_deref(),
    )?;
    let actual_active = config::dependencies::active_root(app_handle, config::dependencies::DEP_DSH);
    let already_running = active_source(app_handle) == CoreSource::App
        && running_npm(app_handle)
        && same_dir(&actual_active, &target_dir);
    if already_running {
        config::try_update_store_dat_setting(app_handle, |setting| {
            setting.active_core = Some(CoreSource::App.as_str().to_string());
        })
        .map_err(|error| format!("CORE_SWITCH_FAILED: {error}"))?;
        return Ok(());
    }
    if !super::super::directory_slot_ready(&target_dir, super::super::directory_core_delivery()) {
        return Err(format!(
            "CORE_VERSION_NOT_DELIVERED: {slot} was not installed from a deepseek-harness-pkg directory payload; reinstall it before switching on Linux"
        ));
    }
    let old_entry = super::super::active_dsh_binary(app_handle);
    let was_running = workflow::has_owned_process(ctx);
    let previous_root =
        config::dependencies::active_root(app_handle, config::dependencies::DEP_DSH);
    let result = async {
        stop_harness_for_core_switch(ctx, app_handle).await?;
        config::dependencies::try_record(
            app_handle,
            config::dependencies::DEP_DSH,
            Some(target_dir),
        )
        .map_err(|error| format!("CORE_SWITCH_FAILED: {error}"))?;
        config::try_update_store_dat_setting(app_handle, |setting| {
            setting.active_core = Some(CoreSource::App.as_str().to_string());
            setting.dsh_core_version = Some(target_version.clone());
        })
        .map_err(|error| format!("CORE_SWITCH_FAILED: {error}"))
    }
    .await;
    if let Err(error) = result {
        let rollback = config::dependencies::try_record(
            app_handle,
            config::dependencies::DEP_DSH,
            Some(previous_root),
        )
        .map_err(|rollback_error| format!("CORE_SWITCH_ROLLBACK_FAILED: {rollback_error}"));
        if was_running
            && !workflow::has_owned_process(ctx)
            && config::core_entry_exists(&ensure_services(app_handle).caches.catalogs, &old_entry)
            && let Err(restart) = Box::pin(workflow::start(
                ctx,
                app_handle.clone(),
            ))
            .await
        {
            return Err(match rollback {
                Ok(()) => format!("{error}; restarting the previous core failed: {restart}"),
                Err(rollback_error) => {
                    format!("{error}; {rollback_error}; restarting the previous core failed: {restart}")
                }
            });
        }
        return Err(match rollback {
            Ok(()) => error,
            Err(rollback_error) => format!("{error}; {rollback_error}"),
        });
    }
    Ok(())
}

pub(super) async fn switch_asar_version(
    ctx: &workflow::instances::ProfileCtx,
    app_handle: &AppHandle,
    slot: &str,
    target_dir: &Path,
) -> Result<(), String> {
    let deps = dependencies_dir(app_handle);
    let active_dir = deps.join("dsh");
    let target_version = read_manifest_dsh_version(&ensure_services(app_handle).caches.catalogs,
        target_dir).unwrap_or_else(|| slot.to_string());
    ensure_app_core_supported(&ensure_services(app_handle).caches, 
        target_dir,
        Some(target_version.as_str()),
        config::manifest::minimum_dsh_version(app_handle).as_deref(),
    )?;

    let running_this_slot = running_asar(app_handle)
        && config::get_dsh_pkg_tag(app_handle).as_deref() == Some(slot)
        && config::core_entry_exists(&ensure_services(app_handle).caches.catalogs,
            &config::dsh_binary_at(&active_dir, app_handle));
    if running_this_slot {
        config::update_store_dat_setting(app_handle, |setting| {
            setting.active_core = Some(CoreSource::App.as_str().to_string());
        });
        return Ok(());
    }

    if config::dependencies::bundled_core_dir(app_handle).is_some() {
        stop_harness_for_core_switch(ctx, app_handle).await?;
        let commit = resolve_tag_commit(app_handle, slot, true).await;
        record_switch_identity(app_handle, slot, &target_version, true, commit);
        config::dependencies::record(app_handle, config::dependencies::DEP_DSH, Some(target_dir.to_path_buf()));
        return Ok(());
    }

    let active_matches_slot = config::get_dsh_pkg_tag(app_handle).as_deref() == Some(slot)
        && config::core_entry_exists(&ensure_services(app_handle).caches.catalogs,
            &config::dsh_binary_at(&active_dir, app_handle));
    if active_matches_slot {
        stop_harness_for_core_switch(ctx, app_handle).await?;
        config::update_store_dat_setting(app_handle, |setting| {
            setting.active_core = Some(CoreSource::App.as_str().to_string());
        });
        config::dependencies::record(app_handle, config::dependencies::DEP_DSH, Some(active_dir));
        return Ok(());
    }

    // 切换前停止运行中的服务，避免目录被进程句柄锁定
    if workflow::has_owned_process(ctx) {
        workflow::stop(ctx, app_handle.clone())
        .await
        .map_err(|e| {
            format!(
                "CORE_SWITCH_STOP_FAILED: failed to stop harness before core switch at {}: {e}",
                active_dir.display()
            )
        })?;
    }
    {
        let handle = app_handle.clone();
        tauri::async_runtime::spawn_blocking(move || {
            workflow::terminate_stale_harness_processes(&handle)
        })
        .await
        .map_err(|e| format!("CORE_SWITCH_STOP_FAILED: {e}"))??;
    }

    let backup_slot = asar_backup_slot(app_handle, &active_dir);
    let backup_dir = safe_slot_path(&deps, &backup_slot)?;
    let holding = deps.join(format!(".backup-holding-{}", std::process::id()));
    let stale_backup = deps.join(format!(".backup-stale-{}", std::process::id()));

    if backup_dir.exists() {
        download::rename_with_retry(&backup_dir, &holding)
            .await
            .map_err(|e| {
                format!(
                    "CORE_SWITCH_FAILED: {} -> {}: {e}",
                    backup_dir.display(),
                    holding.display()
                )
            })?;
    }
    if active_dir.exists()
        && let Err(e) = rename_active_with_resweep(app_handle, &active_dir, &backup_dir).await
    {
        if holding.exists() {
            let _ = download::rename_with_retry(&holding, &backup_dir).await;
        }
        let holders = workflow::core_dir_holders(&active_dir);
        log::error!("CORE_SWITCH_HOLDERS: {holders:?}");
        let holders = if holders.is_empty() {
            "no holders detected (diagnostic may be incomplete)".to_string()
        } else {
            holders.join("; ")
        };
        return Err(format!(
            "CORE_SWITCH_FAILED: {} -> {}: {e} (holders: {holders})",
            active_dir.display(),
            backup_dir.display()
        ));
    }
    if let Err(e) = download::rename_with_retry(target_dir, &active_dir).await {
        let rollback1 = download::rename_with_retry(&backup_dir, &active_dir).await;
        let rollback2 = if holding.exists() {
            download::rename_with_retry(&holding, &backup_dir).await
        } else {
            Ok::<(), std::io::Error>(())
        };
        return Err(format!(
            "CORE_SWITCH_FAILED: {} -> {}: {e} (rollback active: {}, rollback backup: {})",
            target_dir.display(),
            active_dir.display(),
            rollback1.is_ok(),
            rollback2.is_ok()
        ));
    }
    if holding.exists() && !download::remove_dir_with_retry(&holding).await {
        log::warn!(
            "CORE_SWITCH_WARNING: failed to remove stale backup {} after successful switch",
            holding.display()
        );
        if let Err(e) = download::rename_with_retry(&holding, &stale_backup).await {
            log::warn!(
                "CORE_SWITCH_WARNING: failed to rename stale backup to {}: {e}",
                stale_backup.display()
            );
        }
    }

    let commit = resolve_tag_commit(app_handle, slot, true).await;
    record_switch_identity(app_handle, slot, &target_version, true, commit);
    config::dependencies::record(app_handle, config::dependencies::DEP_DSH, Some(active_dir));
    Ok(())
}

pub(super) fn asar_backup_slot(app_handle: &AppHandle, active_dir: &Path) -> String {
    config::get_dsh_pkg_tag(app_handle).unwrap_or_else(|| {
        format!(
            "dsh-{}",
            read_manifest_dsh_version(&ensure_services(app_handle).caches.catalogs, active_dir)
                .unwrap_or_else(|| "unknown".to_string())
        )
    })
}

pub(super) async fn resolve_tag_commit(app_handle: &AppHandle, tag: &str, asar: bool) -> Option<String> {
    if !asar {
        return None;
    }
    match download::fetch_dsh_pkg_tags(app_handle).await {
        Ok(tags) => tags.into_iter().find(|(t, _)| t == tag).map(|(_, c)| c),
        Err(e) => {
            log::warn!("failed to resolve commit for tag {tag}: {e}");
            None
        }
    }
}

pub(super) fn record_switch_identity(
    app_handle: &AppHandle,
    slot: &str,
    version: &str,
    asar: bool,
    commit: Option<String>,
) {
    config::update_store_dat_setting(app_handle, |setting| {
        setting.active_core = Some(CoreSource::App.as_str().to_string());
        if asar {
            setting.dsh_pkg_tag = Some(slot.to_string());
            if let Some(commit) = commit {
                setting.dsh_pkg_commit = Some(commit);
            }
        } else {
            setting.dsh_core_version = Some(version.to_string());
        }
    });
}

pub(super) fn record_managed_core(app_handle: &AppHandle) {
    config::dependencies::record(
        app_handle,
        config::dependencies::DEP_DSH,
        Some(dependencies_dir(app_handle).join("dsh")),
    );
}

pub(super) fn validate_format_switch<R: tauri::Runtime>(
    core: &Path,
    app_handle: &AppHandle<R>,
    tag: &str,
    asar: bool,
) -> Result<(), String> {
    if config::core_archive_in(core).is_some() != asar
        || !config::core_entry_exists(&ensure_services(app_handle).caches.catalogs,
            &config::dsh_binary_at(core, app_handle))
        || trusted_release_version(Some(tag),
            read_manifest_dsh_version(&ensure_services(app_handle).caches.catalogs,
                core).as_deref()).is_none()
    {
        return Err(format!(
            "CORE_ASAR_SWITCH_FAILED: the downloaded core does not match {tag} and the requested format"
        ));
    }
    ensure_app_core_supported(&ensure_services(app_handle).caches, 
        core,
        Some(tag),
        config::manifest::minimum_dsh_version(app_handle).as_deref(),
    )
}

/// 执行基线的 ASAR 开关切换：目标为 ASAR 时走原来的 pkg 归档下载与目录替换；
/// 目标为 npm 通道时用 pnpm 安装对应版本到 `dependencies.npm/<version>` 并切活动根。
pub(crate) async fn switch_format_to(
    ctx: &workflow::instances::ProfileCtx,
    app_handle: &AppHandle,
    asar: bool,
    requested_tag: Option<&str>,
) -> Result<(), String> {
    let transition = workflow::acquire_core_transition(&ensure_services(&
        app_handle).workflow).await?;
    ctx.require_exclusive()?;
    let setting = config::get_store_dat_setting(app_handle);
    if config::dependencies::bundled_core_dir(app_handle).is_some()
        || active_source(app_handle) != CoreSource::App
    {
        return Err("CORE_ASAR_SWITCH_UNSUPPORTED: select an installed managed release to switch its format".into());
    }
    if asar == setting.core_asar && requested_tag.is_none() {
        return Ok(());
    }
    if asar {
        let Some(tag) = requested_tag else {
            return Err("CORE_ASAR_SWITCH_UNSUPPORTED: select an ASAR core version to switch to".into());
        };
        fs_guard::validate_id(tag)?;
        if download::parse_version_from_tag(tag).is_none() {
            return Err(format!(
                "CORE_ASAR_SWITCH_UNSUPPORTED: invalid core release tag {tag}"
            ));
        }
        let deps = dependencies_dir(app_handle);
        std::fs::create_dir_all(&deps)
            .map_err(|error| format!("CORE_ASAR_SWITCH_FAILED: {error}"))?;
        let staging = tempfile::Builder::new()
            .prefix(".core-format-")
            .tempdir_in(&deps)
            .map_err(|error| format!("CORE_ASAR_SWITCH_FAILED: {error}"))?;
        let staged_core = staging.path().join("core");
        download_core_into(ctx, app_handle, tag, &staged_core).await?;
        validate_format_switch(&staged_core, app_handle, tag, true)?;
        let target = deps.join("dsh");
        let backup = target.with_file_name(".dsh.backup");
        let old_entry = super::super::active_dsh_binary(app_handle);
        let was_running = workflow::has_owned_process(ctx);
        let result = async {
            stop_harness_for_core_switch(ctx, app_handle).await?;
            download::commit_staged_install(&staged_core, &target, &backup).await
        }
        .await;
        if let Err(error) = result {
            drop(transition);
            if was_running
                && !workflow::has_owned_process(ctx)
                && config::core_entry_exists(&ensure_services(app_handle).caches.catalogs,
                    &old_entry)
                && let Err(restart) = workflow::start(
                ctx,
                app_handle.clone(),
            )
            .await
            {
                return Err(format!(
                    "CORE_ASAR_SWITCH_FAILED: {error}; restarting the previous core failed: {restart}"
                ));
            }
            return Err(format!("CORE_ASAR_SWITCH_FAILED: {error}"));
        }
        let commit = if setting.dsh_pkg_tag.as_deref() == Some(tag) {
            setting.dsh_pkg_commit.clone()
        } else {
            resolve_tag_commit(app_handle, tag, true).await
        };
        config::update_store_dat_setting(app_handle, |setting| {
            setting.core_asar = true;
            setting.active_core = Some(CoreSource::App.as_str().to_string());
            setting.dsh_pkg_tag = Some(tag.to_string());
            setting.dsh_pkg_commit = commit;
        });
        record_managed_core(app_handle);
        return Ok(());
    }

    let version = if let Some(tag) = requested_tag {
        download::parse_version_from_tag(tag)
            .filter(|version| fs_guard::validate_id(version).is_ok())
    } else {
        read_manifest_dsh_version(
            &ensure_services(app_handle).caches.catalogs,
            &dependencies_dir(app_handle).join("dsh"),
        )
            .or_else(|| config::get_dsh_version(app_handle))
            .filter(|version| fs_guard::validate_id(version).is_ok())
    }
    .ok_or_else(|| {
        "CORE_ASAR_SWITCH_UNSUPPORTED: select a core release to switch to the npm channel"
            .to_string()
    })?;
    let root = config::dependencies::npm_deps_root(app_handle);
    let dest = safe_slot_path(&root, &version)?;
    if !installed_npm_slot(&dest, app_handle)
        || !super::super::directory_slot_ready(&dest, super::super::directory_core_delivery())
    {
        let window = crate::service::workflow::operation_window(app_handle, ctx.profile())
            .ok_or("WINDOW_NOT_FOUND: current profile window missing")?;
        let mut tracker = download::ProgressTracker::new(&window, 1);
        super::super::install_into(
            app_handle,
            &dest,
            &version,
            &mut tracker,
            super::super::PkgInstallSite::CallerSerialized,
        )
        .await?;
    }
    ensure_app_core_supported(&ensure_services(app_handle).caches, 
        &dest,
        Some(&version),
        config::manifest::minimum_dsh_version(app_handle).as_deref(),
    )?;
    let old_entry = super::super::active_dsh_binary(app_handle);
    let previous_root =
        config::dependencies::active_root(app_handle, config::dependencies::DEP_DSH);
    let was_running = workflow::has_owned_process(ctx);
    let result = async {
        stop_harness_for_core_switch(ctx, app_handle).await?;
        config::dependencies::try_record(
            app_handle,
            config::dependencies::DEP_DSH,
            Some(dest),
        )
        .map_err(|error| format!("CORE_ASAR_SWITCH_FAILED: {error}"))?;
        config::try_update_store_dat_setting(app_handle, |setting| {
            setting.core_asar = false;
            setting.active_core = Some(CoreSource::App.as_str().to_string());
            setting.dsh_core_version = Some(version.clone());
        })
        .map_err(|error| format!("CORE_ASAR_SWITCH_FAILED: {error}"))
    }
    .await;
    if let Err(error) = result {
        let rollback = config::dependencies::try_record(
            app_handle,
            config::dependencies::DEP_DSH,
            Some(previous_root),
        )
        .map_err(|rollback_error| format!("CORE_ASAR_SWITCH_ROLLBACK_FAILED: {rollback_error}"));
        drop(transition);
        if was_running
            && !workflow::has_owned_process(ctx)
            && config::core_entry_exists(&ensure_services(app_handle).caches.catalogs, &old_entry)
            && let Err(restart) = workflow::start(
                ctx,
                app_handle.clone(),
            )
            .await
        {
            return Err(match rollback {
                Ok(()) => format!("{error}; restarting the previous core failed: {restart}"),
                Err(rollback_error) => {
                    format!("{error}; {rollback_error}; restarting the previous core failed: {restart}")
                }
            });
        }
        return Err(match rollback {
            Ok(()) => error,
            Err(rollback_error) => format!("{error}; {rollback_error}"),
        });
    }
    Ok(())
}

pub async fn download_version(
    ctx: &workflow::instances::ProfileCtx,
    app_handle: &AppHandle,
    tag: &str,
) -> Result<HarnessCore, String> {
    if !config::get_store_dat_setting(app_handle).core_asar {
        return Err(
            "CORE_ASAR_DISABLED: pkg releases are not downloaded while ASAR is disabled"
                .to_string(),
        );
    }
    // 路径安全：tag 直接进入 `dependencies/<tag>` 槽位路径，需挡 `..`/分隔符
    fs_guard::validate_id(tag)?;
    let dest = safe_slot_path(&dependencies_dir(app_handle), tag)?;
    if installed_asar_slot(&dest, app_handle) {
        return Ok(row_for_tag(app_handle, tag, &dest));
    }

    download_core_into(ctx, app_handle, tag, &dest).await?;
    Ok(row_for_tag(app_handle, tag, &dest))
}

pub async fn install_version(
    ctx: &workflow::instances::ProfileCtx,
    app_handle: &AppHandle,
    version: &str,
) -> Result<HarnessCore, String> {
    fs_guard::validate_id(version)?;
    let _transition_guard = if super::super::directory_core_uses_pkg() {
        None
    } else {
        Some(workflow::acquire_core_transition(&ensure_services(app_handle).workflow).await?)
    };
    let root = npm_dependencies_dir(app_handle);
    let dest = safe_slot_path(&root, version)?;
    if super::super::directory_core_uses_pkg() {
        download::recover_interrupted_commit(&dest)
            .await
            .map_err(|error| format!("CORE_INSTALL_RECOVERY_FAILED: {error}"))?;
    }
    if installed_npm_slot(&dest, app_handle)
        && super::super::directory_slot_ready(&dest, super::super::directory_core_delivery())
    {
        return Ok(row_for_npm_version(app_handle, version, &dest));
    }
    let window = crate::service::workflow::operation_window(app_handle, ctx.profile())
        .ok_or("WINDOW_NOT_FOUND: current profile window missing")?;
    let mut tracker = download::ProgressTracker::new(&window, 1);
    super::super::install_into(
        app_handle,
        &dest,
        version,
        &mut tracker,
        super::super::PkgInstallSite::Standalone(ctx),
    )
    .await?;
    log::info!("Installed dsh core {version} to {}", dest.display());
    Ok(row_for_npm_version(app_handle, version, &dest))
}

pub(super) async fn download_core_into(
    ctx: &workflow::instances::ProfileCtx,
    app_handle: &AppHandle,
    tag: &str,
    dest: &Path,
) -> Result<(), String> {
    let info = download::fetch_dsh_pkg_asset(app_handle, tag, Some(true))
        .await
        .map_err(|error| format!("CORE_METADATA_FAILED: {error}"))?;
    let digest = info.digest.ok_or_else(|| {
        format!("CORE_INTEGRITY_UNAVAILABLE: trusted SHA-256 unavailable for {tag}, cannot download safely")
    })?;
    let window = crate::service::workflow::operation_window(app_handle, ctx.profile())
        .ok_or("WINDOW_NOT_FOUND: current profile window missing")?;
    let mut tracker = download::ProgressTracker::new(&window, 2);
    tracker.start_phase("download", &format!("Downloading core version {tag}"));
    let mut urls = vec![info.asset_url.clone()];
    urls.extend(config::mirror_download_urls(&info.asset_url));
    let buffer = download::download_file_from_sources(&tracker, urls)
        .await
        .map_err(|error| format!("CORE_DOWNLOAD_FAILED: {error}"))?;
    download::verify_sha256(&ensure_services(app_handle).download, &buffer, &digest)
        .map_err(|error| format!("CORE_INTEGRITY_FAILED: {error}"))?;
    tracker.end_phase();
    let name = info
        .asset_url
        .rsplit('/')
        .next()
        .unwrap_or(&info.asset_url)
        .to_string();
    tracker.start_phase("extract", &format!("Extracting core version {tag}"));
    if is_directory_core(dest) {
        preserve_directory_core(
            dest,
            &dependencies_dir(app_handle),
            &format!(".retired-{tag}"),
        )?;
    }
    download::ensure_extract(&tracker, name, buffer, dest.to_path_buf())
        .await
        .map_err(|error| format!("CORE_EXTRACT_FAILED: {error}"))?;
    tracker.end_phase();
    log::info!("Downloaded dsh core {tag} to {}", dest.display());
    Ok(())
}

pub(crate) fn record_local_core_active<R: tauri::Runtime>(app_handle: &tauri::AppHandle<R>) {
    config::update_store_dat_setting(app_handle, |setting| {
        setting.active_core = Some(CoreSource::Local.as_str().to_string());
    });
    // 映射表记录「该依赖由系统环境满足」（`null`），与清单的 `Path | null` 语义一致。
    config::dependencies::record_dsh_system(app_handle);
}
