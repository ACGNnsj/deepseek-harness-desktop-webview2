use super::install::{
    can_defer_pkg_repair_failure, install_lock, plan_pkg_directory_install,
    preserve_installed_version, resolve_installed_update,
};
use super::update::{
    UpdatePrompt, is_update_suppressed, update_check_uses_pkg, update_prompt, version_order,
};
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
    let app = tauri::test::mock_app();
    let services = install_lock(app.handle());
    let lock = &services.desktop.install_lock;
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
    let prompt =
        |latest: &str, active: Option<&str>| update_prompt(false, Some(latest), active);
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
        update_prompt(true, Some("0.2.2-rc.3"), Some("0.2.2-rc.1")),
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

#[test]
fn local_core_update_check_ignores_managed_record() {
    let latest_same = crate::service::download::LatestDshPkg {
        tag: "dsh-0.3.1-49897955952".into(),
        commit: "49897955952".into(),
        asset_url: "https://example.invalid/core.asar.zip".into(),
        digest: Some("digest".into()),
    };
    assert_ne!(
        resolve_installed_update(
            true,
            Some("old-commit"),
            Some("dsh-0.3.1-49897955951"),
            Some("0.3.1"),
            &latest_same,
            &[],
        ),
        crate::service::download::UpdateCheck::UpdateAvailable
    );
    assert_eq!(
        resolve_installed_update(
            false,
            Some("old-commit"),
            Some("dsh-0.3.1-49897955951"),
            Some("0.3.1"),
            &latest_same,
            &[],
        ),
        crate::service::download::UpdateCheck::UpdateAvailable
    );
    let latest_newer = crate::service::download::LatestDshPkg {
        tag: "dsh-0.3.2-49897955953".into(),
        commit: "49897955953".into(),
        asset_url: "https://example.invalid/core.asar.zip".into(),
        digest: Some("digest".into()),
    };
    assert_eq!(
        resolve_installed_update(
            true,
            None,
            None,
            Some("0.3.1"),
            &latest_newer,
            &[],
        ),
        crate::service::download::UpdateCheck::UpdateAvailable
    );
}

#[test]
fn higher_managed_preview_still_blocks_stable_downgrade_when_local_is_active() {
    assert_eq!(
        preserve_installed_version(Some("0.3.1"), Some("0.4.0"), Some("0.3.2")).as_deref(),
        Some("0.4.0")
    );
    assert_eq!(
        preserve_installed_version(Some("0.4.0"), Some("0.3.1"), Some("0.3.2")).as_deref(),
        Some("0.4.0")
    );
    assert_eq!(
        preserve_installed_version(Some("0.3.1"), Some("0.3.1"), Some("0.3.2")),
        None
    );
}

#[test]
fn pkg_directory_plan_repairs_a_same_version_payload_from_pkg() {
    assert_eq!(
        plan_pkg_directory_install(
            true,
            Some("0.3.0-rc.5"),
            Some("0.3.0-rc.5"),
            Some("0.3.0-rc.5"),
            true,
            true,
            false,
            true,
        ),
        (Some("0.3.0-rc.5".into()), true)
    );
    assert_eq!(
        plan_pkg_directory_install(
            true,
            Some("0.3.0-rc.5"),
            Some("0.3.0-rc.5"),
            Some("0.3.0-rc.5"),
            true,
            true,
            true,
            true,
        ),
        (None, false)
    );
}

#[test]
fn pkg_directory_plan_never_downgrades_when_installed_version_has_no_pkg_release() {
    assert_eq!(
        plan_pkg_directory_install(
            true,
            Some("0.3.0-rc.5"),
            Some("0.3.0-rc.5"),
            Some("0.3.0-rc.4"),
            true,
            true,
            false,
            false,
        ),
        (None, false)
    );
    assert_eq!(
        plan_pkg_directory_install(
            true,
            Some("0.3.0-rc.5"),
            Some("0.3.0-rc.5"),
            Some("0.3.0-rc.4"),
            true,
            true,
            false,
            true,
        ),
        (Some("0.3.0-rc.5".into()), true)
    );
}

#[test]
fn pkg_directory_plan_installs_fresh_and_updates_pkg_delivered_slots() {
    assert_eq!(
        plan_pkg_directory_install(
            false,
            None,
            None,
            Some("0.3.0-rc.5"),
            true,
            false,
            false,
            false,
        ),
        (Some("0.3.0-rc.5".into()), true)
    );
    assert_eq!(
        plan_pkg_directory_install(
            true,
            Some("0.3.0-rc.4"),
            Some("0.3.0-rc.4"),
            Some("0.3.0-rc.5"),
            true,
            true,
            true,
            true,
        ),
        (Some("0.3.0-rc.5".into()), true)
    );
    assert_eq!(
        plan_pkg_directory_install(
            true,
            Some("0.3.0-rc.5"),
            Some("0.3.0-rc.5"),
            None,
            false,
            true,
            false,
            false,
        ),
        (None, false)
    );
    assert_eq!(
        plan_pkg_directory_install(
            false,
            None,
            None,
            None,
            false,
            false,
            false,
            false,
        ),
        (None, true)
    );
}

#[test]
fn update_check_follows_the_pkg_source_for_directory_cores_on_pkg_delivery() {
    assert!(update_check_uses_pkg(true, false));
    assert!(update_check_uses_pkg(false, true));
    assert!(!update_check_uses_pkg(false, false));
}

#[test]
fn failed_optional_repair_is_deferred_only_before_commit_and_after_service_restore() {
    let failure = |committed, service_was_running, service_restored, previous_core_runnable| {
        crate::service::workflow::InstallFailure {
            message: "boom".into(),
            committed,
            service_was_running,
            service_restored,
            previous_core_runnable,
        }
    };
    assert!(!can_defer_pkg_repair_failure(
        false,
        &failure(false, true, true, true)
    ));
    assert!(can_defer_pkg_repair_failure(
        true,
        &failure(false, true, true, true)
    ));
    assert!(!can_defer_pkg_repair_failure(
        true,
        &failure(true, true, true, true)
    ));
    assert!(!can_defer_pkg_repair_failure(
        true,
        &failure(false, true, false, true)
    ));
    assert!(can_defer_pkg_repair_failure(
        true,
        &failure(false, false, false, true)
    ));
    assert!(!can_defer_pkg_repair_failure(
        true,
        &failure(false, true, true, false)
    ));
}

#[test]
fn damaged_pkg_directory_core_needs_a_matching_release_instead_of_fake_success() {
    assert_eq!(
        plan_pkg_directory_install(
            false,
            None,
            Some("0.3.0-rc.5"),
            Some("0.3.0-rc.4"),
            true,
            true,
            false,
            false,
        ),
        (None, true)
    );
    assert_eq!(
        plan_pkg_directory_install(
            false,
            None,
            Some("0.3.0-rc.5"),
            Some("0.3.0-rc.4"),
            true,
            true,
            false,
            true,
        ),
        (Some("0.3.0-rc.5".into()), true)
    );
    assert_eq!(
        plan_pkg_directory_install(
            false,
            None,
            Some("0.3.0-rc.4"),
            Some("0.3.0-rc.5"),
            true,
            true,
            false,
            false,
        ),
        (Some("0.3.0-rc.5".into()), true)
    );
    assert_eq!(
        plan_pkg_directory_install(
            false,
            None,
            Some("0.3.0-rc.5"),
            None,
            false,
            true,
            false,
            true,
        ),
        (Some("0.3.0-rc.5".into()), true)
    );
    assert_eq!(
        plan_pkg_directory_install(
            false,
            None,
            Some("0.3.0-rc.5"),
            None,
            false,
            true,
            false,
            false,
        ),
        (None, true)
    );
}

