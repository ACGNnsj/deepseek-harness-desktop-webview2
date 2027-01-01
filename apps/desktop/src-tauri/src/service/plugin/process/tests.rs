use crate::app_services::AppServices;
use std::collections::HashMap;
use std::ffi::OsString;
use std::time::{Duration, Instant};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use super::*;
use super::runner::*;
use super::stream::*;
use super::writer_lock::*;

#[test]
fn desktop_profile_carrier_detects_system_ca_shift() {
    let plain = [
        OsString::from("bin.js"),
        OsString::from("plugin"),
        OsString::from("--profile"),
        OsString::from(crate::service::profile::DESKTOP_PROFILE),
        OsString::from("add"),
    ];
    assert_eq!(desktop_profile_carrier_insert_at(&plain), Some(0));

    let mut shifted = vec![
        OsString::from(crate::config::proxy::NODE_SYSTEM_CA_FLAG),
        OsString::from("bin.js"),
        OsString::from("plugin"),
        OsString::from("--profile"),
        OsString::from(crate::service::profile::DESKTOP_PROFILE),
        OsString::from("add"),
    ];
    assert_eq!(desktop_profile_carrier_insert_at(&shifted), Some(1));

    shifted.insert(0, OsString::from("--require"));
    shifted.insert(1, OsString::from("bridge.cjs"));
    assert_eq!(desktop_profile_carrier_insert_at(&shifted), Some(3));

    let mut with_carrier = vec![
        OsString::from("--require"),
        OsString::from("bridge.cjs"),
    ];
    with_carrier.extend(crate::service::profile::carrier_node_args(false));
    with_carrier.extend([
        OsString::from(crate::config::proxy::NODE_SYSTEM_CA_FLAG),
        OsString::from("bin.js"),
        OsString::from("plugin"),
        OsString::from("--profile"),
        OsString::from(crate::service::profile::DESKTOP_PROFILE),
        OsString::from("add"),
    ]);
    assert_eq!(desktop_profile_carrier_insert_at(&with_carrier), None);
}

#[test]
fn cancellation_flag_decides_the_operation_cancelled_error() {
    let cancelled = AtomicBool::new(false);
    assert!(cancelled_outcome(&cancelled).is_ok());
    cancelled.store(true, Ordering::Relaxed);
    assert_eq!(
        cancelled_outcome(&cancelled).unwrap_err(),
        "PLUGIN_OPERATION_CANCELLED: plugin operation was cancelled"
    );
}

#[test]
fn line_emitter_captures_output_before_signalling_completion() {
    let captured = Arc::new(Mutex::new(String::new()));
    let sink = captured.clone();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<()>(2);
    let handle = std::thread::spawn(move || {
        read_lines(std::io::Cursor::new(b"first\nsecond\n".to_vec()), &sink, |_| {});
        let _ = tx.try_send(());
    });
    handle.join().unwrap();
    assert_eq!(captured.lock().unwrap().as_str(), "first\nsecond\n");
    assert!(rx.try_recv().is_ok());
}

#[tokio::test]
async fn emitter_drain_returns_as_soon_as_the_reader_finishes() {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<()>(2);
    let captured = Arc::new(Mutex::new(String::new()));
    let sink = captured.clone();
    let handle = std::thread::spawn(move || {
        read_lines(std::io::Cursor::new(b"done\n".to_vec()), &sink, |_| {});
        let _ = tx.try_send(());
    });
    let started = Instant::now();
    wait_emitters_done(&mut rx, 1).await;
    assert!(started.elapsed() < Duration::from_millis(100));
    handle.join().unwrap();
    assert_eq!(captured.lock().unwrap().as_str(), "done\n");
}

#[tokio::test]
async fn emitter_drain_is_bounded_when_the_reader_never_finishes() {
    let (_tx, mut rx) = tokio::sync::mpsc::channel::<()>(1);
    let started = Instant::now();
    wait_emitters_done(&mut rx, 1).await;
    assert!(started.elapsed() <= EMITTER_DRAIN_TIMEOUT + Duration::from_millis(100));
}

#[tokio::test]
async fn waiting_profile_mutation_leaves_core_transitions_available() {
    let app_services = AppServices::default();
    let _test_guard = TEST_PROCESS_LOCK.lock().await;
    for block_operation in [true, false] {
        let held = if block_operation {
            acquire_operation_lock(&app_services.plugin).await.unwrap()
        } else {
            acquire_process_lock(&app_services.plugin).await.unwrap()
        };
        let mut mutation = Box::pin(crate::service::profile::mutation::acquire(&app_services));
        assert!(
            tokio::time::timeout(Duration::from_millis(30), &mut mutation)
                .await
                .is_err()
        );
        let transition = tokio::time::timeout(
            Duration::from_secs(5),
            crate::service::workflow::acquire_core_transition(&app_services.workflow),
        )
        .await;
        assert!(
            transition.is_ok(),
            "waiting for plugin operation={block_operation} must leave core transitions available"
        );
        let transition = transition.unwrap().unwrap();
        drop(held);
        assert!(
            tokio::time::timeout(Duration::from_millis(30), &mut mutation)
                .await
                .is_err()
        );
        let operation = tokio::time::timeout(Duration::from_secs(5),
            acquire_operation_lock(&app_services.plugin))
            .await
            .expect("waiting to reacquire the core transition must release plugin locks")
            .unwrap();
        drop(operation);
        drop(transition);
        let mutation = tokio::time::timeout(Duration::from_secs(5), mutation)
            .await
            .unwrap()
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(30),
                acquire_process_lock(&app_services.plugin))
                .await
                .is_err()
        );
        drop(mutation);
    }
}

#[tokio::test]
async fn operation_preparation_waits_for_a_cancelled_process_to_exit() {
    let app_services = AppServices::default();
    let _test_guard = TEST_PROCESS_LOCK.lock().await;
    let scratch = tempfile::tempdir().unwrap();
    let manifest = scratch.path().join("package.json");
    std::fs::write(&manifest, "original").unwrap();
    let process = acquire_process_lock(&app_services.plugin).await.unwrap();
    let mut preparation = Box::pin(async {
        let _operation = acquire_operation_lock(&app_services.plugin).await.unwrap();
        std::fs::write(&manifest, "prepared").unwrap();
    });

    assert!(
        tokio::time::timeout(Duration::from_millis(30), &mut preparation)
            .await
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(&manifest).unwrap(), "original");
    drop(process);
    tokio::time::timeout(Duration::from_secs(5), preparation)
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&manifest).unwrap(), "prepared");
}

#[tokio::test]
async fn profile_reset_waits_for_plugin_postverification_after_process_exit() {
    let app_services = AppServices::default();
    let _test_guard = TEST_PROCESS_LOCK.lock().await;
    let scratch = tempfile::tempdir().unwrap();
    let profile = scratch.path().join("profile");
    std::fs::create_dir(&profile).unwrap();
    let marker = profile.join("plugin-state");
    std::fs::write(&marker, "installed").unwrap();
    let operation = acquire_operation_lock(&app_services.plugin).await.unwrap();
    let process = acquire_process_lock(&app_services.plugin).await.unwrap();
    drop(process);
    let mut reset = Box::pin(async {
        let mutation = crate::service::profile::mutation::acquire(&app_services).await.unwrap();
        let root = scratch.path().to_path_buf();
        mutation
            .spawn_blocking(move || {
                crate::service::profile::reset_with_root(&root, "profile")
            })
            .await
            .unwrap()
            .unwrap();
    });

    assert!(
        tokio::time::timeout(Duration::from_millis(30), &mut reset)
            .await
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "installed");
    std::fs::write(&marker, "verified").unwrap();
    drop(operation);
    tokio::time::timeout(Duration::from_secs(5), reset)
        .await
        .unwrap();
    assert!(!marker.exists());
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(profile.join("package.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["name"], "dsh-profile-profile");
}

#[tokio::test]
async fn cancelled_profile_mutation_keeps_locks_until_blocking_work_finishes() {
    let app_services = AppServices::default();
    let _test_guard = TEST_PROCESS_LOCK.lock().await;
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().to_path_buf();
    let marker = root.join("profile/plugin-state");
    std::fs::create_dir(root.join("profile")).unwrap();
    std::fs::write(&marker, "installed").unwrap();
    let mutation = crate::service::profile::mutation::acquire(&app_services).await.unwrap();
    let (started, entered) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let (finished, completed) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        mutation
            .spawn_blocking(move || {
                started.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(10)).unwrap();
                crate::service::profile::reset_with_root(&root, "profile").unwrap();
                finished.send(()).unwrap();
            })
            .await
            .unwrap();
    });
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .unwrap()
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(
        tokio::time::timeout(Duration::from_millis(30),
            acquire_operation_lock(&app_services.plugin))
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(30),
            acquire_process_lock(&app_services.plugin))
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(
            Duration::from_millis(30),
            crate::service::workflow::acquire_core_transition(&app_services.workflow),
        )
        .await
        .is_err()
    );
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "installed");
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), completed)
        .await
        .unwrap()
        .unwrap();
    let operation = tokio::time::timeout(Duration::from_secs(5),
        acquire_operation_lock(&app_services.plugin))
        .await
        .unwrap()
        .unwrap();
    drop(operation);
    assert!(!marker.exists());
}

#[tokio::test]
async fn unconfirmed_process_cleanup_refuses_profile_mutation_without_writing() {
    let app_services = AppServices::default();
    let _test_guard = TEST_PROCESS_LOCK.lock().await;
    let scratch = tempfile::tempdir().unwrap();
    let marker = scratch.path().join("profile/plugin-state");
    std::fs::create_dir(scratch.path().join("profile")).unwrap();
    std::fs::write(&marker, "installed").unwrap();
    let owner = new_process_owner();
    let reason = "PLUGIN_PROCESS_CLEANUP_FAILED: test process is still active";
    mark_process_cleanup_failed(&app_services.plugin, owner, reason.into());
    let result = crate::service::profile::mutation::acquire(&app_services).await;
    clear_process_cleanup_failed(&app_services.plugin, owner);
    match result {
        Err(error) => assert_eq!(error, reason),
        Ok(_) => panic!("profile mutation must refuse unconfirmed process cleanup"),
    }
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "installed");
}

#[test]
fn drain_captured_preserves_exact_output_and_clears_shared_buffer() {
    let captured = Arc::new(Mutex::new(
        "stdout  \r\n\tstderr\0中文\npartial\r".to_string(),
    ));

    assert_eq!(
        drain_captured(captured.clone()),
        "stdout  \r\n\tstderr\0中文\npartial\r"
    );
    assert_eq!(*captured.lock().unwrap(), "");
    assert_eq!(drain_captured(captured.clone()), "");

    captured.lock().unwrap().push_str("late stderr");
    assert_eq!(drain_captured(captured.clone()), "late stderr");
    assert_eq!(*captured.lock().unwrap(), "");
}

#[test]
fn drain_captured_returns_empty_without_recovering_poisoned_buffer() {
    let captured = Arc::new(Mutex::new("retained output".to_string()));
    let writer = captured.clone();
    assert!(std::thread::spawn(move || {
        let _guard = writer.lock().unwrap();
        panic!("poison isolated capture buffer");
    })
    .join()
    .is_err());

    assert_eq!(drain_captured(captured.clone()), "");
    assert!(captured.is_poisoned());
    assert_eq!(
        *captured.lock().unwrap_err().into_inner(),
        "retained output"
    );
}

#[test]
fn plugin_env_removals_strips_inherited_pnpm_routing_unless_explicitly_set() {
    let envs = HashMap::from([
        ("DSH_PREFER_BUNDLED_PNPM".to_string(), "1".to_string()),
        ("DSH_PNPM_BIN".to_string(), "C:\\app\\pnpm.cjs".to_string()),
        ("DSH_HOME".to_string(), "C:\\home".to_string()),
    ]);

    let removals = plugin_env_removals(&envs);

    assert!(!removals.contains(&"DSH_PREFER_BUNDLED_PNPM"));
    assert!(!removals.contains(&"DSH_PNPM_BIN"));
    assert!(!removals.contains(&"DSH_HOME"));
    for key in [
        "DSH_PNPM",
        "DSH_PNPM_CLI",
        "DSH_TOOLCHAIN_PNPM_CLI",
        "DSH_TOOLCHAIN_PNPM_NATIVE",
    ] {
        assert!(removals.contains(&key), "{key} must not leak from parent env");
    }
}

#[tokio::test]
async fn stale_guard_cannot_clear_a_new_process_for_the_same_owner() {
    let app_services = AppServices::default();
    let _test_guard = TEST_PROCESS_LOCK.lock().await;
    let owner = new_process_owner();
    let stale = PidGuard::set(&app_services.plugin, owner, 100);
    let current = PidGuard::set(&app_services.plugin, owner, 200);

    drop(stale);
    assert_eq!(active_plugin_pid(&app_services.plugin, owner), Some(200));

    drop(current);
    assert_eq!(active_plugin_pid(&app_services.plugin, owner), None);
}

#[tokio::test]
async fn cleanup_failure_clears_before_lock_handoff_and_preserves_other_owner() {
    let app_services = AppServices::default();
    let _test_guard = TEST_PROCESS_LOCK.lock().await;
    let guard = acquire_process_lock(&app_services.plugin).await.unwrap();
    let owner = new_process_owner();
    let pid_guard = PidGuard::set(&app_services.plugin, owner, 100);
    let reason = "PLUGIN_PROCESS_CLEANUP_FAILED: test process is still active".to_string();
    mark_process_cleanup_failed(&app_services.plugin, owner, reason.clone());

    let waiter = tokio::spawn({ let services = app_services.plugin.clone();
        async move { acquire_process_lock(&services).await } });
    tokio::task::yield_now().await;
    assert!(
        waiter.is_finished(),
        "active cleanup failure should wake a queued waiter"
    );
    assert_eq!(waiter.await.unwrap().unwrap_err(), reason);

    clear_process_cleanup_failed(&app_services.plugin, owner);
    let handoff = tokio::spawn({ let services = app_services.plugin.clone();
        async move { acquire_process_lock(&services).await } });
    tokio::task::yield_now().await;
    assert!(
        !handoff.is_finished(),
        "waiter should queue after failure clears while guard remains held"
    );
    drop(pid_guard);
    drop(guard);
    assert!(handoff.await.unwrap().is_ok());
    assert_eq!(active_plugin_pid(&app_services.plugin, owner), None);

    let guard = acquire_process_lock(&app_services.plugin).await.unwrap();
    let other_owner = new_process_owner();
    let stale_pid_guard = PidGuard::set(&app_services.plugin, owner, 101);
    let other_reason =
        "PLUGIN_PROCESS_CLEANUP_FAILED: another owner is still active".to_string();
    mark_process_cleanup_failed(&app_services.plugin, other_owner, other_reason.clone());
    release_process_cleanup(&app_services.plugin, owner, stale_pid_guard, guard);

    assert_eq!(
        acquire_process_lock(&app_services.plugin).await.unwrap_err(),
        other_reason,
        "clearing a stale owner must not remove another owner's failure"
    );
    clear_process_cleanup_failed(&app_services.plugin, other_owner);

    let tree_reason = "PNPM_PROBE_TREE_CLEANUP_FAILED: tree exit is unconfirmed".to_string();
    mark_process_cleanup_failed(&app_services.plugin, owner, tree_reason.clone());
    mark_process_cleanup_failed(&app_services.plugin, owner,
        "PNPM_PROBE_TIMEOUT: cleanup started".to_string());
    let retained = cleanup_failure_sender(&app_services.plugin).borrow().clone();
    assert_eq!(process_cleanup_failure(&app_services.plugin, owner), Some(tree_reason.clone()));
    clear_process_cleanup_failed(&app_services.plugin, owner);
    assert_eq!(retained, Some((owner, tree_reason)));
}

#[test]
fn cleanup_classifier_keeps_ordinary_install_failures_best_effort() {
    for blocked in [
        "PNPM_PROBE_TREE_CLEANUP_FAILED: tree exit is unconfirmed",
        "PNPM_PROBE_CLEANUP_TIMEOUT: pnpm version probe cleanup did not finish within 5 seconds",
        "PLUGIN_PROCESS_CLEANUP_FAILED: test process is still active",
        "PLUGIN_PROCESS_COORDINATOR_DROPPED: cleanup coordinator ended unexpectedly",
        "PREINSTALL_WAIT: wait task failed",
        "INTERNAL_PLUGIN_PROCESS_REAP_TIMEOUT: owner remained active",
        "INTERNAL_PLUGIN_INSTALL_FAILED: PLUGIN_PROCESS_CLEANUP_FAILED: active child",
        "INTERNAL_PLUGIN_INSTALL_FAILED: INTERNAL_PLUGIN_INSTALL_FAILED: PREINSTALL_WAIT: no confirmation",
    ] {
        assert!(
            is_process_cleanup_failure(blocked),
            "{blocked} must terminate startup instead of warning"
        );
    }
    for best_effort in [
        "PNPM_PROBE_LOCK_TIMEOUT: timed out waiting for the process lock",
        "PNPM_PROBE_TIMEOUT: pnpm version probe timed out but the process was recycled",
        "PNPM_PROBE_TASK_FAILED: task panicked",
        "PNPM_INSTALL_FAILED: exit code 1: ERR_PNPM_UNEXPECTED_STORE",
        "INTERNAL_PLUGIN_INSTALL_FAILED: pnpm add failed",
        "DEPRECATED_PLUGIN_UNINSTALL_FAILED: dshmarket: missing",
        "PRESET_PLUGIN_STILL_MISSING: 修复后仍缺失以下插件产物",
    ] {
        assert!(
            !is_process_cleanup_failure(best_effort),
            "{best_effort} must stay best-effort"
        );
    }
}

#[test]
fn internal_plugin_policy_blocks_remain_fatal_when_wrapped() {
    for blocked in [
        "PLUGIN_VERSION_INCOMPATIBLE: []",
        "INTERNAL_PLUGIN_INSTALL_FAILED: PLUGIN_VERSION_INCOMPATIBLE: []",
        "INTERNAL_PLUGIN_INSTALL_FAILED: INTERNAL_PLUGIN_INSTALL_FAILED: PLUGIN_VERSION_INCOMPATIBLE: []",
        "PLUGIN_POLICY_BLOCKED: []",
        "INTERNAL_PLUGIN_INSTALL_FAILED: PLUGIN_POLICY_BLOCKED: []",
        "INTERNAL_PLUGIN_INSTALL_FAILED: INTERNAL_PLUGIN_INSTALL_FAILED: PLUGIN_POLICY_BLOCKED: []",
        "INTERNAL_PLUGIN_INSTALL_TIMEOUT: plugin install exceeded 600 seconds",
        "INTERNAL_PLUGIN_INSTALL_FAILED: INTERNAL_PLUGIN_INSTALL_TIMEOUT: plugin install exceeded 600 seconds",
        "INTERNAL_PLUGIN_INSTALL_CANCELLED: plugin install was cancelled",
        "INTERNAL_PLUGIN_INSTALL_FAILED: INTERNAL_PLUGIN_INSTALL_FAILED: INTERNAL_PLUGIN_INSTALL_CANCELLED: plugin install was cancelled",
        "INTERNAL_PLUGIN_REDIRECTION_TRUST_ENFORCED: 内置插件入口不可读（os error 448）",
    ] {
        assert!(is_internal_plugin_startup_failure(blocked));
    }
    assert!(!is_internal_plugin_startup_failure(
        "INTERNAL_PLUGIN_INSTALL_FAILED: pnpm add failed"
    ));
    assert!(!is_internal_plugin_startup_failure(
        "INTERNAL_PLUGIN_INSTALL_FAILED: pnpm output mentions PLUGIN_VERSION_INCOMPATIBLE: []"
    ));
    assert!(!is_internal_plugin_startup_failure(
        "INTERNAL_PLUGIN_SOURCE_MISSING: optional bundle source missing"
    ));
}

#[test]
fn orphan_lock_clears_only_for_exited_positive_pid() {
    let alive = |_: u32| false;
    let exited = |_: u32| true;
    assert!(orphan_lock_should_clear("1234\n", exited));
    assert!(!orphan_lock_should_clear("1234\n", alive));
    assert!(!orphan_lock_should_clear("", exited));
    assert!(!orphan_lock_should_clear("   \n", exited));
    assert!(!orphan_lock_should_clear("not-a-pid", exited));
    assert!(!orphan_lock_should_clear("-1", exited));
    assert!(!orphan_lock_should_clear("0", exited));
}

#[test]
fn orphan_lock_file_is_removed_for_dead_holder_and_kept_for_live_one() {
    let dir = std::env::temp_dir().join(format!(
        "dsh-orphan-lock-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = plugin_writer_lock_path(&dir);

    let live = std::process::id();
    std::fs::write(&path, format!("{live}\n")).unwrap();
    assert!(
        !clear_orphan_plugin_writer_lock(&dir),
        "live holder must never be touched"
    );
    assert!(path.exists());

    std::fs::write(&path, "garbage").unwrap();
    assert!(!clear_orphan_plugin_writer_lock(&dir));
    assert!(path.exists());

    std::fs::write(&path, format!("{}\n", u32::MAX - 1)).unwrap();
    assert!(
        clear_orphan_plugin_writer_lock(&dir),
        "unknown/absent pid counts as exited"
    );
    assert!(!path.exists());

    assert!(!clear_orphan_plugin_writer_lock(&dir), "no lock, no-op");
    std::fs::remove_dir_all(&dir).unwrap();
}

fn writer_lock_test_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dsh-writer-lock-{}-{:?}-{tag}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn writer_lock_records_holder_and_releases_on_drop() {
    let dir = writer_lock_test_dir("release");
    let path = plugin_writer_lock_path(&dir);

    let guard = acquire_plugin_writer_lock(&dir).unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap().trim(),
        std::process::id().to_string()
    );

    drop(guard);
    assert!(!path.exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn writer_lock_takes_over_dead_holder() {
    let dir = writer_lock_test_dir("takeover");
    let path = plugin_writer_lock_path(&dir);
    std::fs::write(&path, "4000000\n").unwrap();

    let guard = acquire_plugin_writer_lock(&dir).unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap().trim(),
        std::process::id().to_string()
    );

    drop(guard);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn writer_lock_reclaims_claim_left_by_exited_process() {
    let dir = writer_lock_test_dir("stale-claim");
    let path = plugin_writer_lock_path(&dir);
    let record = "4000000\n".to_string();
    std::fs::write(&path, &record).unwrap();
    let claim = path.with_file_name(format!(
        "package.json.lock.takeover-{:016x}",
        lock_record_hash(&record)
    ));
    std::fs::write(&claim, "3999999\n").unwrap();

    let guard = acquire_plugin_writer_lock(&dir).unwrap();
    assert!(!claim.exists());

    drop(guard);
    std::fs::remove_dir_all(&dir).unwrap();
}
