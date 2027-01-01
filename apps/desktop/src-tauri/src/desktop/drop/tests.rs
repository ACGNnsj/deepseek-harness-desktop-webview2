use super::grant::{
    DROP_GRANT_MAX_ENTRIES, DROP_GRANT_TTL, DropGrantStore, consume_dropped_path_waiting,
    consume_dropped_path_waiting_until, drop_grants, grant_dropped_paths,
};
#[cfg(windows)]
use super::identity::{grant_identity, opened_identity};
#[cfg(windows)]
use super::reader::{
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN, is_cloud_recall_attributes,
};
#[cfg(any(unix, windows))]
use super::reader::read_granted_file;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[test]
fn grant_is_webview_scoped_single_use_and_expires() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sample.png");
    std::fs::write(&file, b"png").unwrap();
    let canonical = dunce::canonicalize(&file).unwrap();

    let mut store = DropGrantStore::default();
    let t0 = Instant::now();
    store.grant_at("main", &[file.clone()], t0);

    // 其他 webview 不可消费
    assert!(store.consume_at("remote-1", &canonical, t0).is_none());
    // 正确 webview 仅能消费一次
    assert!(store.consume_at("main", &canonical, t0).is_some());
    assert!(store.consume_at("main", &canonical, t0).is_none());

    // 过期后不可消费
    store.grant_at("main", &[file], t0);
    assert!(
        store
            .consume_at(
                "main",
                &canonical,
                t0 + DROP_GRANT_TTL + Duration::from_secs(1)
            )
            .is_none()
    );
}

#[test]
fn regrant_at_capacity_does_not_evict_unrelated_grant() {
    let dir = tempfile::tempdir().unwrap();
    let files: Vec<PathBuf> = (0..DROP_GRANT_MAX_ENTRIES)
        .map(|index| {
            let file = dir.path().join(format!("sample-{index}.png"));
            std::fs::write(&file, b"png").unwrap();
            file
        })
        .collect();
    let mut store = DropGrantStore::default();
    let t0 = Instant::now();
    store.grant_at("main", &files, t0);

    // 满容量时复签已存在的首个文件，不应淘汰其他有效授权
    store.grant_at("main", &[files[0].clone()], t0);
    let second = dunce::canonicalize(&files[1]).unwrap();
    assert!(store.consume_at("main", &second, t0).is_some());
}

#[test]
fn repeated_drop_of_same_file_allows_one_read_per_drop() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sample.png");
    std::fs::write(&file, b"png").unwrap();
    let canonical = dunce::canonicalize(&file).unwrap();

    let mut store = DropGrantStore::default();
    let t0 = Instant::now();
    store.grant_at("main", &[file.clone()], t0);
    // 慢速前置文件处理期间同一图片被再次拖放，不应让先发起的那次读取被误拒
    store.grant_at("main", &[file], t0);

    assert!(store.consume_at("main", &canonical, t0).is_some());
    assert!(store.consume_at("main", &canonical, t0).is_some());
    assert!(store.consume_at("main", &canonical, t0).is_none());
}

#[cfg(windows)]
#[test]
fn file_identity_differs_through_parent_junction_swap() {
    let dir = tempfile::tempdir().unwrap();
    let real_dir = dir.path().join("real");
    let other_dir = dir.path().join("other");
    std::fs::create_dir_all(&real_dir).unwrap();
    std::fs::create_dir_all(&other_dir).unwrap();
    let real_file = real_dir.join("sample.png");
    let other_file = other_dir.join("sample.png");
    std::fs::write(&real_file, b"real").unwrap();
    std::fs::write(&other_file, b"other").unwrap();

    let granted =
        grant_identity(&dunce::canonicalize(&real_file).unwrap()).expect("real file identity");

    // 父目录被 junction 指向另一目录后，打开的是同名但不同的文件，
    // 已打开句柄的身份必须与签发时不同（消费读取时据此拒绝）。
    let junction = dir.path().join("link");
    use std::os::windows::process::CommandExt;
    let mut command = std::process::Command::new("cmd");
    command
        .args([
            "/C",
            "mklink",
            "/J",
            junction.to_str().unwrap(),
            other_dir.to_str().unwrap(),
        ])
        .creation_flags(0x0800_0000); // CREATE_NO_WINDOW，避免无控制台测试机弹窗口
    let status = command.status().unwrap();
    assert!(status.success());
    let swapped = std::fs::File::open(junction.join("sample.png")).unwrap();
    assert_ne!(opened_identity(&swapped), Some(granted));

    let same = std::fs::File::open(&real_file).unwrap();
    assert_eq!(opened_identity(&same), Some(granted));
}

#[cfg(windows)]
#[test]
fn read_rejects_file_swapped_via_parent_junction_after_grant() {
    let dir = tempfile::tempdir().unwrap();
    let real_dir = dir.path().join("real");
    let other_dir = dir.path().join("other");
    std::fs::create_dir_all(&real_dir).unwrap();
    std::fs::create_dir_all(&other_dir).unwrap();
    let real_file = real_dir.join("sample.png");
    std::fs::write(&real_file, b"real").unwrap();
    std::fs::write(other_dir.join("sample.png"), b"other").unwrap();

    let mut store = DropGrantStore::default();
    let t0 = Instant::now();
    store.grant_at("main", &[real_file.clone()], t0);
    let canonical = dunce::canonicalize(&real_file).unwrap();
    let identity = store
        .consume_at("main", &canonical, t0)
        .expect("grant issued");

    // 授权消费后、打开文件前，把父目录整个换成指向 other/ 的 junction：
    // 按原规范化路径打开得到的是同名他文件，必须在读取内容前被拒绝。
    let hidden_dir = dir.path().join("real-hidden");
    std::fs::rename(&real_dir, &hidden_dir).unwrap();
    use std::os::windows::process::CommandExt;
    let mut command = std::process::Command::new("cmd");
    command
        .args([
            "/C",
            "mklink",
            "/J",
            real_dir.to_str().unwrap(),
            other_dir.to_str().unwrap(),
        ])
        .creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    assert!(command.status().unwrap().success());

    assert_eq!(
        read_granted_file(&canonical, identity),
        Err("DROP_BYTES_UNAUTHORIZED".to_string())
    );
    // 移除 junction 本身（不跟随到目标），便于临时目录清理
    let _ = std::fs::remove_dir(&real_dir);
}

#[cfg(unix)]
#[test]
fn read_rejects_file_swapped_via_parent_symlink_after_grant() {
    let dir = tempfile::tempdir().unwrap();
    let real_dir = dir.path().join("real");
    let other_dir = dir.path().join("other");
    std::fs::create_dir_all(&real_dir).unwrap();
    std::fs::create_dir_all(&other_dir).unwrap();
    let real_file = real_dir.join("sample.png");
    std::fs::write(&real_file, b"real").unwrap();
    std::fs::write(other_dir.join("sample.png"), b"other").unwrap();

    let mut store = DropGrantStore::default();
    let t0 = Instant::now();
    store.grant_at("main", &[real_file.clone()], t0);
    let canonical = dunce::canonicalize(&real_file).unwrap();
    let identity = store
        .consume_at("main", &canonical, t0)
        .expect("grant issued");

    let hidden_dir = dir.path().join("real-hidden");
    std::fs::rename(&real_dir, &hidden_dir).unwrap();
    std::os::unix::fs::symlink(&other_dir, &real_dir).unwrap();

    assert_eq!(
        read_granted_file(&canonical, identity),
        Err("DROP_BYTES_UNAUTHORIZED".to_string())
    );
    let _ = std::fs::remove_file(&real_dir);
}

#[cfg(windows)]
#[test]
fn cloud_recall_attributes_detect_onedrive_placeholders() {
    const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x20;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    assert!(is_cloud_recall_attributes(FILE_ATTRIBUTE_RECALL_ON_OPEN));
    assert!(is_cloud_recall_attributes(
        FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
    ));
    assert!(is_cloud_recall_attributes(
        FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
    ));
    assert!(!is_cloud_recall_attributes(FILE_ATTRIBUTE_ARCHIVE));
    // 普通符号链接只有重解析点属性，不得被当成云占位符走普通打开。
    assert!(!is_cloud_recall_attributes(FILE_ATTRIBUTE_REPARSE_POINT));
}

#[test]
fn consume_waits_for_async_grant_to_land() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("async.png");
    std::fs::write(&file, b"png").unwrap();
    let canonical = dunce::canonicalize(&file).unwrap();
    let late_file = file.clone();
    let granter_app = tauri::test::mock_app().handle().clone();
    let app = granter_app.clone();
    let granter = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(120));
        grant_dropped_paths(&granter_app, "test-async-grant", &[late_file]);
    });
    let consumed = consume_dropped_path_waiting(&app, "test-async-grant", &canonical);
    granter.join().unwrap();
    assert!(consumed.is_some());
}

#[test]
fn consume_timeout_while_locked_preserves_grant() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("locked.png");
    std::fs::write(&file, b"png").unwrap();
    let canonical = dunce::canonicalize(&file).unwrap();
    let app = tauri::test::mock_app().handle().clone();
    grant_dropped_paths(&app, "test-locked-grant", &[file]);

    // 占用全局锁模拟临界区被占用：等待期限内消费不了，超时放弃本次
    // 请求，但授权条目本身不被消费掉，解锁后仍可正常读取。
    let services = drop_grants(&app);
    let _guard = services.desktop.drop_grants.lock().unwrap();
    let label = "test-locked-grant".to_string();
    let waited_canonical = canonical.clone();
    let app_handle = app.clone();
    let blocked = std::thread::spawn(move || {
        consume_dropped_path_waiting_until(
            &app_handle,
            &label,
            &waited_canonical,
            Duration::from_millis(300),
        )
    });
    assert!(blocked.join().unwrap().is_none());
    drop(_guard);

    let consumed = consume_dropped_path_waiting(&app, "test-locked-grant", &canonical);
    assert!(consumed.is_some());
}
