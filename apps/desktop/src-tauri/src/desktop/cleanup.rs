//! 桌面端一键清理编排：旧核心槽位与 WebView（browser guest）闲置缓存的预览与执行。
//!
//! 处于 `desktop` 层（单向依赖 `service::core` / `service::workflow` 与 `desktop::window`），
//! 对 `bridge` 只暴露 `preview` 与 `execute` 两个入口，封装以下不变量：
//! 1. `execute` 全程持有非阻塞核心切换互斥锁（忙时快速失败），防止误删切换中的目标槽位；
//! 2. 执行前复扫并与预览数量比对，范围变化即返回 `CLEANUP_SCOPE_CHANGED` 中止；
//! 3. guest 目录只删除预览确认的候选集合（不得二次扫描扩大范围），并逐项复查 lease/预留。

use std::path::{Path, PathBuf};

use crate::desktop::window::{BrowserGuestCleanupScan, BrowserGuestDirDelete};
use crate::AppHandle;

/// 一键清理预览：旧核心槽位与 WebView（browser guest）缓存的可回收量。
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, specta::Type)]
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
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, specta::Type)]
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

trait CleanupBackend {
    type TransitionGuard;

    fn try_acquire_core_transition(&self) -> Result<Self::TransitionGuard, String>;
    async fn scan_core_slots(&self) -> Result<(usize, Vec<(String, PathBuf, u64)>), String>;
    async fn scan_guest_dirs(&self) -> Result<BrowserGuestCleanupScan, String>;
    async fn delete_core_slots(&self, candidates: &[(String, PathBuf, u64)]) -> (usize, usize, u64);
    async fn delete_guest_dir_if_idle(&self, path: &Path) -> BrowserGuestDirDelete;
}

struct TauriCleanupBackend<'a>(&'a AppHandle);

impl CleanupBackend for TauriCleanupBackend<'_> {
    type TransitionGuard = tokio::sync::OwnedMutexGuard<()>;

    fn try_acquire_core_transition(&self) -> Result<Self::TransitionGuard, String> {
        crate::service::workflow::try_acquire_core_transition(
            &crate::app_services::ensure_services(self.0).workflow,
        )
    }

    async fn scan_core_slots(&self) -> Result<(usize, Vec<(String, PathBuf, u64)>), String> {
        crate::service::core::scan_core_cleanup(self.0).await
    }

    async fn scan_guest_dirs(&self) -> Result<BrowserGuestCleanupScan, String> {
        // guest 缓存扫描放进阻塞线程池，避免数万文件遍历占用 Tokio worker。
        let app = self.0.clone();
        tokio::task::spawn_blocking(move || {
            crate::desktop::window::scan_browser_guest_cleanup(&app)
        })
        .await
        .map_err(|e| format!("CLEANUP_SCAN_JOIN_FAILED: {e}"))?
    }

    async fn delete_core_slots(&self, candidates: &[(String, PathBuf, u64)]) -> (usize, usize, u64) {
        crate::service::core::delete_core_cleanup_slots(self.0, candidates).await
    }

    async fn delete_guest_dir_if_idle(&self, path: &Path) -> BrowserGuestDirDelete {
        crate::desktop::window::delete_browser_guest_dir_if_idle(self.0, path).await
    }
}

async fn preview_with<B: CleanupBackend>(backend: &B) -> Result<CleanupPreview, String> {
    let (old_slot_count, sized_candidates) = backend.scan_core_slots().await?;
    let guest_scan = backend.scan_guest_dirs().await?;
    let old_slot_bytes: u64 = sized_candidates.iter().map(|(_, _, bytes)| *bytes).sum();
    let guest_bytes: u64 = guest_scan.candidates.iter().map(|(_, bytes)| *bytes).sum();
    Ok(CleanupPreview {
        old_slot_count,
        old_slot_bytes,
        guest_dir_count: guest_scan.candidates.len(),
        guest_bytes,
        total_bytes: old_slot_bytes + guest_bytes,
        in_use_guest_dirs: guest_scan.in_use_dirs,
    })
}

async fn execute_with<B: CleanupBackend>(
    backend: &B,
    expected_old_slot_count: usize,
    expected_guest_dir_count: usize,
) -> Result<CleanupReport, String> {
    let _transition_guard = backend.try_acquire_core_transition()?;
    let (old_slot_count, sized_candidates) = backend.scan_core_slots().await?;
    let guest_preview = backend.scan_guest_dirs().await?;
    // 执行范围不得超出确认时预览的范围：以候选数量为准比对（删除集合由扫描名称决定，
    // 逐项删除时还有激活/lease 复查）。字节数只作回执展示、不做精确比对——guest 目录在
    // 面板关闭后仍会被 WebView2 写入 journal/cache，字节漂移不代表范围变化。
    if old_slot_count != expected_old_slot_count
        || guest_preview.candidates.len() != expected_guest_dir_count
    {
        return Err(format!(
            "CLEANUP_SCOPE_CHANGED: cleanup scope changed since preview (slots {}->{}, guests {}->{})",
            expected_old_slot_count,
            old_slot_count,
            expected_guest_dir_count,
            guest_preview.candidates.len()
        ));
    }
    let (removed_slots, failed_slots, freed_slot_bytes) =
        backend.delete_core_slots(&sized_candidates).await;

    // 只删除预览扫描确认的 guest 候选：槽位删除期间关闭的面板释放的 lease
    // 不得把新目录纳入本次删除（用户未确认该范围）。
    let mut report = CleanupReport {
        removed_slots,
        freed_slot_bytes,
        failed_slots,
        removed_guest_dirs: 0,
        freed_guest_bytes: 0,
        failed_guest_dirs: 0,
        skipped_in_use_guest_dirs: guest_preview.in_use_dirs,
    };
    for (path, bytes) in &guest_preview.candidates {
        match backend.delete_guest_dir_if_idle(path).await {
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
                log::warn!(
                    "BROWSER_GUEST_CLEANUP_FAILED: could not remove {}",
                    path.display()
                );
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

/// 一键清理预览：旧核心槽位与 WebView 缓存的可回收量（只统计，不删除）。
pub async fn preview(app_handle: &AppHandle) -> Result<CleanupPreview, String> {
    preview_with(&TauriCleanupBackend(app_handle)).await
}

/// 一键清理执行：删除全部非激活旧核心槽位与无 lease 的 WebView 缓存目录。
/// `expected_*_count` 为用户确认时预览的数量，扫描数量不一致即中止（`CLEANUP_SCOPE_CHANGED`）。
pub async fn execute(
    app_handle: &AppHandle,
    expected_old_slot_count: usize,
    expected_guest_dir_count: usize,
) -> Result<CleanupReport, String> {
    execute_with(
        &TauriCleanupBackend(app_handle),
        expected_old_slot_count,
        expected_guest_dir_count,
    )
    .await
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use super::{execute_with, preview_with, CleanupBackend, CleanupPreview, CleanupReport};
    use crate::desktop::window::{BrowserGuestCleanupScan, BrowserGuestDirDelete};

    struct MockCleanupBackend {
        transition_busy: bool,
        core_slots: Vec<(String, PathBuf, u64)>,
        guest_candidates: Vec<(PathBuf, u64)>,
        in_use_guest_dirs: usize,
        core_delete_outcome: (usize, usize, u64),
        guest_delete_outcomes: HashMap<PathBuf, fn() -> BrowserGuestDirDelete>,
        events: Mutex<Vec<String>>,
        deleted_guest_paths: Mutex<Vec<PathBuf>>,
    }

    impl MockCleanupBackend {
        fn new() -> Self {
            Self {
                transition_busy: false,
                core_slots: Vec::new(),
                guest_candidates: Vec::new(),
                in_use_guest_dirs: 0,
                core_delete_outcome: (0, 0, 0),
                guest_delete_outcomes: HashMap::new(),
                events: Mutex::new(Vec::new()),
                deleted_guest_paths: Mutex::new(Vec::new()),
            }
        }
    }

    impl CleanupBackend for MockCleanupBackend {
        type TransitionGuard = ();

        fn try_acquire_core_transition(&self) -> Result<Self::TransitionGuard, String> {
            self.events.lock().unwrap().push("lock".to_string());
            if self.transition_busy {
                Err("CORE_TRANSITION_BUSY: another core operation is in progress".to_string())
            } else {
                Ok(())
            }
        }

        async fn scan_core_slots(&self) -> Result<(usize, Vec<(String, PathBuf, u64)>), String> {
            self.events.lock().unwrap().push("scan_core".to_string());
            Ok((self.core_slots.len(), self.core_slots.clone()))
        }

        async fn scan_guest_dirs(&self) -> Result<BrowserGuestCleanupScan, String> {
            self.events.lock().unwrap().push("scan_guest".to_string());
            Ok(BrowserGuestCleanupScan {
                candidates: self.guest_candidates.clone(),
                in_use_dirs: self.in_use_guest_dirs,
            })
        }

        async fn delete_core_slots(
            &self,
            _candidates: &[(String, PathBuf, u64)],
        ) -> (usize, usize, u64) {
            self.events.lock().unwrap().push("delete_core".to_string());
            self.core_delete_outcome
        }

        async fn delete_guest_dir_if_idle(&self, path: &Path) -> BrowserGuestDirDelete {
            self.events.lock().unwrap().push("delete_guest".to_string());
            self.deleted_guest_paths
                .lock()
                .unwrap()
                .push(path.to_path_buf());
            self.guest_delete_outcomes
                .get(path)
                .map(|factory| factory())
                .unwrap_or(BrowserGuestDirDelete::Removed)
        }
    }

    #[tokio::test]
    async fn preview_aggregates_slot_and_guest_reclaimable_bytes() {
        let mut backend = MockCleanupBackend::new();
        backend.core_slots = vec![
            ("dsh-0.1.0".into(), PathBuf::from("/slots/dsh-0.1.0"), 1000),
            ("dsh-0.2.0".into(), PathBuf::from("/slots/dsh-0.2.0"), 2500),
        ];
        backend.guest_candidates = vec![
            (PathBuf::from("/guests/dsh-browser-1"), 400),
            (PathBuf::from("/guests/dsh-browser-2"), 600),
        ];
        backend.in_use_guest_dirs = 1;

        let preview = preview_with(&backend).await.expect("preview should succeed");
        assert_eq!(
            preview,
            CleanupPreview {
                old_slot_count: 2,
                old_slot_bytes: 3500,
                guest_dir_count: 2,
                guest_bytes: 1000,
                total_bytes: 4500,
                in_use_guest_dirs: 1,
            }
        );
        assert_eq!(*backend.events.lock().unwrap(), vec!["scan_core", "scan_guest"]);
    }

    #[tokio::test]
    async fn execute_fails_fast_when_core_transition_lock_is_busy() {
        let mut backend = MockCleanupBackend::new();
        backend.transition_busy = true;

        let error = execute_with(&backend, 1, 1).await.unwrap_err();
        assert!(error.starts_with("CORE_TRANSITION_BUSY:"));
        assert_eq!(*backend.events.lock().unwrap(), vec!["lock"]);
    }

    #[tokio::test]
    async fn execute_aborts_without_deleting_when_scope_drifts_from_preview() {
        let mut backend = MockCleanupBackend::new();
        backend.core_slots = vec![("dsh-0.1.0".into(), PathBuf::from("/slots/dsh-0.1.0"), 1000)];
        backend.guest_candidates = vec![(PathBuf::from("/guests/dsh-browser-1"), 400)];

        let error = execute_with(&backend, 2, 1).await.unwrap_err();
        assert_eq!(
            error,
            "CLEANUP_SCOPE_CHANGED: cleanup scope changed since preview (slots 2->1, guests 1->1)"
        );
        assert_eq!(
            *backend.events.lock().unwrap(),
            vec!["lock", "scan_core", "scan_guest"]
        );
        assert!(backend.deleted_guest_paths.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn execute_tallies_mixed_slot_and_guest_outcomes_within_preview_scope() {
        let removed_path = PathBuf::from("/guests/dsh-browser-removed");
        let in_use_path = PathBuf::from("/guests/dsh-browser-in-use");
        let failed_path = PathBuf::from("/guests/dsh-browser-failed");

        let mut backend = MockCleanupBackend::new();
        backend.core_slots = vec![
            ("dsh-0.1.0".into(), PathBuf::from("/slots/dsh-0.1.0"), 1000),
            ("dsh-0.2.0".into(), PathBuf::from("/slots/dsh-0.2.0"), 2000),
        ];
        backend.core_delete_outcome = (1, 1, 1000);
        backend.guest_candidates = vec![
            (removed_path.clone(), 500),
            (in_use_path.clone(), 700),
            (failed_path.clone(), 900),
        ];
        backend.in_use_guest_dirs = 2;
        backend
            .guest_delete_outcomes
            .insert(removed_path.clone(), || BrowserGuestDirDelete::Removed);
        backend
            .guest_delete_outcomes
            .insert(in_use_path.clone(), || BrowserGuestDirDelete::InUse);
        backend
            .guest_delete_outcomes
            .insert(failed_path.clone(), || BrowserGuestDirDelete::Failed);

        let report = execute_with(&backend, 2, 3)
            .await
            .expect("execute should succeed");
        assert_eq!(
            report,
            CleanupReport {
                removed_slots: 1,
                freed_slot_bytes: 1000,
                failed_slots: 1,
                removed_guest_dirs: 1,
                freed_guest_bytes: 500,
                failed_guest_dirs: 1,
                skipped_in_use_guest_dirs: 3,
            }
        );
        assert_eq!(
            *backend.deleted_guest_paths.lock().unwrap(),
            vec![removed_path, in_use_path, failed_path]
        );
    }
}
