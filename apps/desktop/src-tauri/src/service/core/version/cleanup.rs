use super::*;

pub async fn remove_version(app_handle: &AppHandle, id: &str) -> Result<(), String> {
    // 随包内核随安装包分发，是内网/离线环境唯一的兜底内核：删掉就只能重装应用才能恢复。
    if id == BUNDLED_CORE_ID {
        return Err(
            "CORE_BUNDLED_PROTECTED: the bundled core ships with the app and cannot be removed"
                .to_string(),
        );
    }
    let _transition_guard = workflow::acquire_core_transition(&ensure_services(&
        app_handle).workflow).await?;
    let retired = id.strip_prefix("app-retired-");
    let Some(tag) = retired.or_else(|| id.strip_prefix("app-")) else {
        return Err(format!("CORE_INVALID_ID: {id}"));
    };
    // 路径安全：tag 需通过字符集白名单（tag 形如 `dsh-0.1.0-rc.8-<commit>`），
    // 拒绝 `..`、分隔符等，防止 `remove_core("app-..")` 把目标推出依赖根目录。
    fs_guard::validate_id(tag)?;
    let dir = match (
        existing_slot_dir(app_handle, tag),
        existing_npm_slot_dir(app_handle, tag),
    ) {
        (Some(dir), _) => dir,
        (None, Some(dir)) => dir,
        (None, None) => return Err(format!("CORE_VERSION_NOT_FOUND: {tag}")),
    };
    let active_root = config::dependencies::active_root(app_handle, config::dependencies::DEP_DSH);
    let active_here = active_source(app_handle) == CoreSource::App && same_dir(&active_root, &dir);
    if retired.is_none() && active_here {
        return Err(format!(
            "CORE_ACTIVE_VERSION: cannot remove in-use version {tag}"
        ));
    }

    if retired.is_some() && !is_directory_core(&dir) {
        return Err(format!("CORE_INVALID_ID: {id}"));
    }

    // 快速路径：目录未被任何进程持有，一次删掉，全程不碰运行中的服务。
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => {
            log::info!("Removed dsh core slot {tag} at {}", dir.display());
            return Ok(());
        }
        Err(e) => {
            log::warn!("dsh core slot {tag} is locked ({e}); stopping the service before retry");
        }
    }

    // 慢路径：目录仍被句柄锁定（可能是上一份激活副本的残留进程加载着它）。
    // 共享槽位可能被任意档案的运行中服务持有，逐一停掉确实持有进程的档案。
    for ctx in workflow::instances::all_contexts() {
        if workflow::has_owned_process(&ctx)
            && let Err(e) = workflow::stop(&ctx, app_handle.clone()).await
        {
            log::warn!("failed to stop harness before core removal: {e}");
        }
    }
    if !download::remove_dir_with_retry(&dir).await {
        return Err(format!(
            "CORE_REMOVE_FAILED: cannot remove {}",
            dir.display()
        ));
    }
    log::info!("Removed dsh core slot {tag} after stopping the service");
    Ok(())
}

pub(super) fn slot_is_prunable(name: &str, active_tag: Option<&str>) -> bool {
    if active_tag == Some(name) {
        return false;
    }
    let Some(rest) = name.strip_prefix("dsh-") else {
        return false;
    };
    if !rest.starts_with(|c: char| c.is_ascii_digit()) {
        return false;
    }
    rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && name
            .rsplit('-')
            .next()
            .is_some_and(|tail| !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()))
}

pub(super) fn slot_prune_targets(mut slots: Vec<(String, std::time::SystemTime)>, keep: usize) -> Vec<String> {
    slots.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    slots.into_iter().skip(keep).map(|(name, _)| name).collect()
}

pub(super) fn clear_dangling_pkg_tag(app_handle: &AppHandle) {
    let Some(tag) = config::get_dsh_pkg_tag(app_handle) else {
        return;
    };
    if existing_slot_dir(app_handle, &tag).is_some() {
        return;
    }
    config::update_store_dat_setting(app_handle, |setting| {
        if setting.dsh_pkg_tag.as_deref() == Some(tag.as_str()) {
            setting.dsh_pkg_tag = None;
            setting.dsh_pkg_commit = None;
        }
    });
    log::info!("CORE_SLOT_PRUNE_DANGLING_TAG: cleared dangling dsh_pkg_tag {tag}");
}

/// `dependencies` 下可回收槽位的扫描结果（同步扫描，供 `spawn_blocking` 调用）。
pub(super) struct CoreSlotScan {
    /// 与当前 `core_asar` 模式一致的槽位（启动回收按 `SLOT_PRUNE_KEEP` 保留最近若干个）。
    current_slots: Vec<(String, PathBuf, std::time::SystemTime)>,
    /// 形态与当前模式不一致的历史槽位（当前模式不会加载，按 `LEGACY_FORMAT_PRUNE_KEEP` 处理）。
    legacy_slots: Vec<(String, PathBuf, std::time::SystemTime)>,
    skip_name: usize,
    skip_not_dir: usize,
    skip_symlink: usize,
    skip_not_installed: usize,
}

impl CoreSlotScan {
    fn candidate_count(&self) -> usize {
        self.current_slots.len() + self.legacy_slots.len()
    }

    /// 全部候选槽位的名称与路径（供删除循环按名查找并核对路径）。
    fn candidates(&self) -> Vec<(String, PathBuf)> {
        self.current_slots
            .iter()
            .chain(self.legacy_slots.iter())
            .map(|(name, path, _)| (name.clone(), path.clone()))
            .collect()
    }
}

pub(super) fn scan_core_slots<R: tauri::Runtime>(
    app_handle: &AppHandle<R>,
    deps: &Path,
    active_tag: Option<&str>,
) -> Result<CoreSlotScan, String> {
    let mut scan = CoreSlotScan {
        current_slots: Vec::new(),
        legacy_slots: Vec::new(),
        skip_name: 0,
        skip_not_dir: 0,
        skip_symlink: 0,
        skip_not_installed: 0,
    };
    // 依赖根尚不存在（仅用随包核心、从未下载）视为零槽位而非错误，
    // 否则预览/执行清理会连同 guest 缓存统计一起整体失败。
    let entries = match std::fs::read_dir(deps) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(scan),
        Err(e) => return Err(format!("CORE_SLOT_PRUNE_READ_FAILED: {e}")),
    };
    // 用户显式核心（DSH_CLI_PATH / PATH 发现）可能指向槽位内的目录版核心：
    // 它不在 dsh_pkg_tag 管控下，按格式归入 legacy 后会被当旧槽位删除。
    let in_use_bin = find_user_dsh_bin(app_handle);
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !slot_is_prunable(&name, active_tag) {
            scan.skip_name += 1;
            continue;
        }
        let path = entry.path();
        if !path.is_dir() {
            scan.skip_not_dir += 1;
            continue;
        }
        if in_use_bin.as_ref().is_some_and(|bin| bin.starts_with(&path)) {
            scan.skip_name += 1;
            continue;
        }
        if entry.file_type().is_ok_and(|t| t.is_symlink()) {
            scan.skip_symlink += 1;
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        if installed_slot(&path, app_handle) {
            scan.current_slots.push((name, path, modified));
        } else if any_installed_slot(&path, app_handle) {
            scan.legacy_slots.push((name, path, modified));
        } else {
            scan.skip_not_installed += 1;
        }
    }
    Ok(scan)
}

pub(super) struct CoreSlotDeleteOutcome {
    removed: usize,
    failed: usize,
    freed_bytes: u64,
}

/// 按名删除候选槽位。`candidates` 是扫描时的名称+路径+体积，删除前重新经
/// `safe_slot_path` 核对仍在依赖根内、且未被切为激活版本。启动回收传 0 体积，
/// 免去每个槽位全盘遍历的开销；一键清理传扫描时统计的体积供回执使用。
pub(super) async fn delete_core_slots<R: tauri::Runtime>(
    app_handle: &AppHandle<R>,
    deps: &Path,
    candidates: &[(String, PathBuf, u64)],
    targets: &[String],
) -> CoreSlotDeleteOutcome {
    let mut outcome = CoreSlotDeleteOutcome {
        removed: 0,
        failed: 0,
        freed_bytes: 0,
    };
    let in_use_bin = find_user_dsh_bin(app_handle);
    for name in targets {
        let Some((_, dir, measured_bytes)) = candidates.iter().find(|(n, _, _)| n == name) else {
            continue;
        };
        let slot = match safe_slot_path(deps, name) {
            Ok(slot) => slot,
            Err(error) => {
                outcome.failed += 1;
                log::warn!("CORE_SLOT_PRUNE_FAILED: unsafe slot path for {name}: {error}");
                continue;
            }
        };
        if slot != *dir {
            outcome.failed += 1;
            log::warn!("CORE_SLOT_PRUNE_FAILED: slot path mismatch for {name}");
            continue;
        }
        if config::get_dsh_pkg_tag(app_handle).as_deref() == Some(name.as_str()) {
            log::info!("CORE_SLOT_PRUNE_SKIP: {name} became active during prune");
            continue;
        }
        if in_use_bin.as_ref().is_some_and(|bin| bin.starts_with(&slot)) {
            log::info!("CORE_SLOT_PRUNE_SKIP: {name} contains the in-use local core binary");
            continue;
        }
        let bytes = *measured_bytes;
        if !download::remove_dir_with_retry(&slot).await {
            outcome.failed += 1;
            log::warn!("CORE_SLOT_PRUNE_FAILED: could not remove stale slot {}", slot.display());
        } else {
            outcome.removed += 1;
            outcome.freed_bytes += bytes;
            log::info!("Removed stale dsh core slot {name} at {}", slot.display());
        }
    }
    outcome
}

/// 一键清理预览：旧核心槽位与 WebView（browser guest）缓存的可回收量。
#[derive(Clone, Debug, Default, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CleanupPreview {
    /// 非激活旧核心槽位数量（含与当前格式不一致的历史槽位）。
    pub old_slot_count: usize,
    pub old_slot_bytes: u64,
    /// 无活跃 lease 的 browser guest 数据目录数量。
    pub guest_dir_count: usize,
    pub guest_bytes: u64,
    pub total_bytes: u64,
    /// 正在使用、跳过清理的 guest 目录数量。
    pub in_use_guest_dirs: usize,
}

/// 一键清理执行结果。
#[derive(Clone, Debug, Default, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CleanupReport {
    pub removed_slots: usize,
    pub freed_slot_bytes: u64,
    pub failed_slots: usize,
    pub removed_guest_dirs: usize,
    pub freed_guest_bytes: u64,
    pub failed_guest_dirs: usize,
    pub skipped_in_use_guest_dirs: usize,
}

/// 扫描一键清理候选：全部非激活旧槽位（不应用启动回收的保留数，含体积）与无 lease 的
/// guest 目录。槽位与目录的同步遍历（每个旧槽位可达数万文件）放进阻塞线程池，
/// 不占 Tokio worker。槽位在扫描时统计体积并随候选返回：预览回执与执行删除共用同一份
/// 数字，执行时与确认预览不一致即中止，不重复遍历。
pub(super) async fn scan_cleanup(
    app_handle: &AppHandle,
) -> Result<(CoreSlotScan, Vec<(String, PathBuf, u64)>, crate::desktop::window::BrowserGuestCleanupScan), String> {
    let deps = dependencies_dir(app_handle);
    let active_tag = config::get_dsh_pkg_tag(app_handle);
    let app = app_handle.clone();
    tokio::task::spawn_blocking(move || -> Result<_, String> {
        let scan = scan_core_slots(&app, &deps, active_tag.as_deref())?;
        let sized_candidates: Vec<(String, PathBuf, u64)> = scan
            .candidates()
            .iter()
            .map(|(name, path)| (name.clone(), path.clone(), download::dir_size_bytes(path)))
            .collect();
        let guest_scan = crate::desktop::window::scan_browser_guest_cleanup(&app)?;
        Ok((scan, sized_candidates, guest_scan))
    })
    .await
    .map_err(|e| format!("CLEANUP_SCAN_JOIN_FAILED: {e}"))?
}

/// 设置页「一键清理」的预览（只统计，不删除任何文件）。
pub async fn preview_cleanup(app_handle: &AppHandle) -> Result<CleanupPreview, String> {
    let (scan, sized_candidates, guest_scan) = scan_cleanup(app_handle).await?;
    let guest_bytes = guest_scan.candidates.iter().map(|(_, bytes)| *bytes).sum();
    let slot_bytes: u64 = sized_candidates.iter().map(|(_, _, bytes)| *bytes).sum();
    Ok(CleanupPreview {
        old_slot_count: scan.candidate_count(),
        old_slot_bytes: slot_bytes,
        guest_dir_count: guest_scan.candidates.len(),
        guest_bytes,
        total_bytes: slot_bytes + guest_bytes,
        in_use_guest_dirs: guest_scan.in_use_dirs,
    })
}

/// 设置页「一键清理」执行：删除全部非激活旧核心槽位与无 lease 的
/// WebView 缓存目录。手动触发时不应用启动回收的保留数（用户已在预览中确认范围）。
/// 全程持有核心切换互斥锁（非阻塞获取，忙时快速失败）：切换进行中目标槽位
/// 尚未成为激活版本，仅靠删除前复查激活态会把它误删；拿锁串行化后不会发生。
/// guest 目录只删除预览扫描确认的候选（不得二次扫描扩大范围），
/// 删除每轮重试前仍复查 lease/预留，避免执行期间新打开的面板被删。
pub async fn execute_cleanup(
    app_handle: &AppHandle,
    expected_old_slot_count: usize,
    expected_guest_dir_count: usize,
) -> Result<CleanupReport, String> {
    let _transition_guard = workflow::try_acquire_core_transition(&ensure_services(&
        app_handle).workflow)?;
    let deps = dependencies_dir(app_handle);
    let (scan, sized_candidates, guest_preview) = scan_cleanup(app_handle).await?;
    // 执行范围不得超出确认时预览的范围：以候选数量为准比对（删除集合由扫描名称决定，
    // 逐项删除时还有激活/lease 复查）。字节数只作回执展示、不做精确比对——guest 目录在
    // 面板关闭后仍会被 WebView2 写入 journal/cache，字节漂移不代表范围变化。
    if scan.candidate_count() != expected_old_slot_count
        || guest_preview.candidates.len() != expected_guest_dir_count
    {
        return Err(format!(
            "CLEANUP_SCOPE_CHANGED: cleanup scope changed since preview (slots {}->{}, guests {}->{})",
            expected_old_slot_count,
            scan.candidate_count(),
            expected_guest_dir_count,
            guest_preview.candidates.len()
        ));
    }
    let targets: Vec<String> = sized_candidates.iter().map(|(name, _, _)| name.clone()).collect();
    let slot_outcome = delete_core_slots(app_handle, &deps, &sized_candidates, &targets).await;

    // 只删除预览扫描确认的 guest 候选：槽位删除期间关闭的面板释放的 lease
    // 不得把新目录纳入本次删除（用户未确认该范围）。
    let mut report = CleanupReport {
        removed_slots: slot_outcome.removed,
        freed_slot_bytes: slot_outcome.freed_bytes,
        failed_slots: slot_outcome.failed,
        removed_guest_dirs: 0,
        freed_guest_bytes: 0,
        failed_guest_dirs: 0,
        skipped_in_use_guest_dirs: guest_preview.in_use_dirs,
    };
    for (path, bytes) in &guest_preview.candidates {
        match crate::desktop::window::delete_browser_guest_dir_if_idle(app_handle, path).await {
            crate::desktop::window::BrowserGuestDirDelete::Removed => {
                report.removed_guest_dirs += 1;
                report.freed_guest_bytes += *bytes;
                log::info!("Removed browser guest cache directory at {}", path.display());
            }
            crate::desktop::window::BrowserGuestDirDelete::InUse => {
                report.skipped_in_use_guest_dirs += 1;
            }
            crate::desktop::window::BrowserGuestDirDelete::Failed => {
                report.failed_guest_dirs += 1;
                log::warn!("BROWSER_GUEST_CLEANUP_FAILED: could not remove {}", path.display());
            }
        }
    }
    log::info!(
        "CLEANUP_DONE: removed_slots={} freed_slot_bytes={} failed_slots={} removed_guest_dirs={} freed_guest_bytes={} failed_guest_dirs={} skipped_in_use_guest_dirs={}",
        report.removed_slots,
        report.freed_slot_bytes,
        report.failed_slots,
        report.removed_guest_dirs,
        report.freed_guest_bytes,
        report.failed_guest_dirs,
        report.skipped_in_use_guest_dirs
    );
    Ok(report)
}

pub async fn prune_stale_slots(app_handle: &AppHandle) -> Result<(), String> {
    if workflow::instances::all_contexts()
        .iter()
        .any(workflow::has_owned_process)
    {
        log::info!("CORE_SLOT_PRUNE_SKIP: owned core process is running, will retry on next launch");
        return Ok(());
    }
    clear_dangling_pkg_tag(app_handle);
    let deps = dependencies_dir(app_handle);
    let active_tag = config::get_dsh_pkg_tag(app_handle);
    let scan_app = app_handle.clone();
    let scan_deps = deps.clone();
    let scan_active = active_tag.clone();
    let scan = tokio::task::spawn_blocking(move || {
        scan_core_slots(&scan_app, &scan_deps, scan_active.as_deref())
    })
    .await
    .map_err(|e| format!("CORE_SLOT_PRUNE_JOIN_FAILED: {e}"))??;
    // 当前格式槽位保留最近 SLOT_PRUNE_KEEP 个；历史格式槽位当前模式不会加载，
    // 按 LEGACY_FORMAT_PRUNE_KEEP 回收（默认 0 = 全部删除）。
    let mut targets = slot_prune_targets(
        scan.current_slots
            .iter()
            .map(|(n, _, t)| (n.clone(), *t))
            .collect(),
        SLOT_PRUNE_KEEP,
    );
    targets.extend(slot_prune_targets(
        scan.legacy_slots
            .iter()
            .map(|(n, _, t)| (n.clone(), *t))
            .collect(),
        LEGACY_FORMAT_PRUNE_KEEP,
    ));
    log::info!(
        "CORE_SLOT_PRUNE_PLAN: candidates={} targets={} keep={} legacy_keep={} skip_name={} skip_not_dir={} skip_symlink={} skip_not_installed={}",
        scan.candidate_count(),
        targets.len(),
        SLOT_PRUNE_KEEP,
        LEGACY_FORMAT_PRUNE_KEEP,
        scan.skip_name,
        scan.skip_not_dir,
        scan.skip_symlink,
        scan.skip_not_installed
    );
    let candidates: Vec<(String, PathBuf, u64)> = scan
        .candidates()
        .into_iter()
        .map(|(name, path)| (name, path, 0))
        .collect();
    let outcome = delete_core_slots(app_handle, &deps, &candidates, &targets).await;
    log::info!("CORE_SLOT_PRUNE_DONE: removed={} failed={}", outcome.removed, outcome.failed);
    Ok(())
}

