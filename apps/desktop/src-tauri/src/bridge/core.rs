//! Harness Core 多版本与本地核心切换。
//!
//! 管理本地 CLI 核心与预打包的各个发布版本，支持切换活动核心、下载历史版本
//! 到槽位、卸载已下载的历史版本，以及通过用户包管理器 CLI 更新本地核心。

use crate::bridge::error::IpcError;

use crate::AppHandle;
use crate::service::core;

#[tauri::command]
#[specta::specta]
pub async fn get_cores(
    app_handle: AppHandle,
    core_asar: Option<bool>,
) -> Vec<core::HarnessCore> {
    core::list(&app_handle, core_asar).await
}

/// 切换活动核心（id: `local` | `app` | `app-<tag>`；持久化 + 预打包版本目录
/// 互换；自动重启由前端负责）
#[tauri::command]
#[specta::specta]
pub async fn set_active_core(
    window: crate::Window,
    app_handle: AppHandle,
    id: String,
) -> Result<core::HarnessCore, IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    core::set_active(&ctx, &app_handle, &id).await.map_err(IpcError::from_legacy)
}

/// 下载指定 tag 的预打包核心到历史槽位（不激活；切换由 `set_active_core` 完成）
#[tauri::command]
#[specta::specta]
pub async fn download_core(
    window: crate::Window,
    app_handle: AppHandle,
    tag: String,
) -> Result<core::HarnessCore, IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    core::download_version(&ctx, &app_handle, &tag).await.map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn install_core(
    window: crate::Window,
    app_handle: AppHandle,
    version: String,
) -> Result<core::HarnessCore, IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    core::install_version(&ctx, &app_handle, &version).await.map_err(IpcError::from_legacy)
}

/// 卸载已下载的历史版本（激活中的版本不可卸载）
#[tauri::command]
#[specta::specta]
pub async fn remove_core(app_handle: AppHandle, id: String) -> Result<(), IpcError> {
    core::remove_version(&app_handle, &id).await.map_err(IpcError::from_legacy)
}

/// guest 缓存扫描放进阻塞线程池，避免数万文件遍历占用 Tokio worker。
async fn scan_browser_guest_cleanup(
    app_handle: &AppHandle,
) -> Result<crate::desktop::window::BrowserGuestCleanupScan, IpcError> {
    let app = app_handle.clone();
    tokio::task::spawn_blocking(move || {
        crate::desktop::window::scan_browser_guest_cleanup(&app)
    })
    .await
    .map_err(|e| format!("CLEANUP_SCAN_JOIN_FAILED: {e}"))?
    .map_err(IpcError::from_legacy)
}

/// 一键清理预览：旧核心槽位与 WebView 缓存的可回收量（只统计，不删除）。
#[tauri::command]
#[specta::specta]
pub async fn get_cleanup_preview(app_handle: AppHandle) -> Result<core::CleanupPreview, IpcError> {
    let (old_slot_count, sized_candidates) = core::scan_core_cleanup(&app_handle).await?;
    let guest_scan = scan_browser_guest_cleanup(&app_handle).await?;
    let old_slot_bytes: u64 = sized_candidates.iter().map(|(_, _, bytes)| *bytes).sum();
    let guest_bytes: u64 = guest_scan.candidates.iter().map(|(_, bytes)| *bytes).sum();
    Ok(core::CleanupPreview {
        old_slot_count,
        old_slot_bytes,
        guest_dir_count: guest_scan.candidates.len(),
        guest_bytes,
        total_bytes: old_slot_bytes + guest_bytes,
        in_use_guest_dirs: guest_scan.in_use_dirs,
    })
}

/// 一键清理执行：删除全部非激活旧核心槽位与无 lease 的 WebView 缓存目录。
/// `expected_*_count` 为用户确认时预览的数量，扫描数量不一致即中止（CLEANUP_SCOPE_CHANGED）。
// 全程持有核心切换互斥锁（非阻塞获取，忙时快速失败）：切换进行中目标槽位
// 尚未成为激活版本，仅靠删除前复查激活态会把它误删；拿锁串行化后不会发生。
// guest 目录只删除预览扫描确认的候选（不得二次扫描扩大范围），
// 删除每轮重试前仍复查 lease/预留，避免执行期间新打开的面板被删。
#[tauri::command]
#[specta::specta]
pub async fn execute_cleanup(
    app_handle: AppHandle,
    expected_old_slot_count: usize,
    expected_guest_dir_count: usize,
) -> Result<core::CleanupReport, IpcError> {
    let _transition_guard = crate::service::workflow::try_acquire_core_transition(
        &crate::app_services::ensure_services(&app_handle).workflow,
    )?;
    let (old_slot_count, sized_candidates) = core::scan_core_cleanup(&app_handle).await?;
    let guest_preview = scan_browser_guest_cleanup(&app_handle).await?;
    // 执行范围不得超出确认时预览的范围：以候选数量为准比对（删除集合由扫描名称决定，
    // 逐项删除时还有激活/lease 复查）。字节数只作回执展示、不做精确比对——guest 目录在
    // 面板关闭后仍会被 WebView2 写入 journal/cache，字节漂移不代表范围变化。
    if old_slot_count != expected_old_slot_count
        || guest_preview.candidates.len() != expected_guest_dir_count
    {
        return Err(IpcError::from(format!(
            "CLEANUP_SCOPE_CHANGED: cleanup scope changed since preview (slots {}->{}, guests {}->{})",
            expected_old_slot_count,
            old_slot_count,
            expected_guest_dir_count,
            guest_preview.candidates.len()
        )));
    }
    let (removed_slots, failed_slots, freed_slot_bytes) =
        core::delete_core_cleanup_slots(&app_handle, &sized_candidates).await;

    // 只删除预览扫描确认的 guest 候选：槽位删除期间关闭的面板释放的 lease
    // 不得把新目录纳入本次删除（用户未确认该范围）。
    let mut report = core::CleanupReport {
        removed_slots,
        freed_slot_bytes,
        failed_slots,
        removed_guest_dirs: 0,
        freed_guest_bytes: 0,
        failed_guest_dirs: 0,
        skipped_in_use_guest_dirs: guest_preview.in_use_dirs,
    };
    use crate::desktop::window::BrowserGuestDirDelete;
    for (path, bytes) in &guest_preview.candidates {
        match crate::desktop::window::delete_browser_guest_dir_if_idle(&app_handle, path).await {
            BrowserGuestDirDelete::Removed => {
                report.removed_guest_dirs += 1;
                report.freed_guest_bytes += *bytes;
                log::info!("Removed browser guest cache directory at {}", path.display());
            }
            BrowserGuestDirDelete::InUse => {
                report.skipped_in_use_guest_dirs += 1;
            }
            BrowserGuestDirDelete::Failed => {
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

/// 核心引擎当前是否以 asar 归档分发（设置 → 核心 → 高级选项）
#[tauri::command]
#[specta::specta]
pub async fn get_core_asar(app_handle: AppHandle) -> bool {
    crate::config::get_store_dat_setting(&app_handle).core_asar
}

#[tauri::command]
#[specta::specta]
pub async fn set_core_asar(
    window: crate::Window,
    app_handle: AppHandle,
    enabled: bool,
    tag: Option<String>,
) -> Result<(), IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    core::switch_format_to(&ctx, &app_handle, enabled, tag.as_deref()).await.map_err(IpcError::from_legacy)
}

#[tauri::command]
#[specta::specta]
pub async fn update_local_core(
    window: crate::Window,
    app_handle: AppHandle,
) -> Result<String, IpcError> {
    let ctx =
        crate::service::workflow::instances::ProfileCtx::for_window(&app_handle, window.label());
    core::update_local_core(&ctx, app_handle).await.map_err(IpcError::from_legacy)
}
