use std::fs;
use std::path::{Path, PathBuf};
use super::*;

#[test]
fn progress_percent_never_emits_nan_or_inf() {
    // 总长已知：常规百分比
    assert_eq!(download_progress_percent(50, 100), 50.0);
    assert_eq!(download_progress_percent(0, 100), 0.0);
    // 总长未知（0）：返回 -1 而非 inf/NaN（除零保护）
    assert_eq!(download_progress_percent(50, 0), -1.0);
    // 尚未开始且总长未知也不产生 NaN
    assert_eq!(download_progress_percent(0, 0), -1.0);
    // 数值绝对不出现非有限值
    for pct in [
        download_progress_percent(50, 0),
        download_progress_percent(0, 0),
    ] {
        assert!(pct.is_finite(), "progress must be finite, got {pct}");
    }
}

#[test]
fn sha256_verification_accepts_only_matching_digest() {
    let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert!(verify_sha256(&DownloadServices::default(), b"abc", expected).is_ok());
    assert!(verify_sha256(&DownloadServices::default(), b"changed", expected).is_err());
    assert!(verify_sha256(&DownloadServices::default(), b"abc", "not-a-digest").is_err());
}

#[test]
fn verify_sha256_reuses_streamed_digest_then_falls_back_to_full_hash() {
    let services = DownloadServices::default();
    let buffer = b"abc".to_vec();
    services.download_digests
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(buffer.as_ptr() as usize, "wrong-streamed-digest".to_string());
    assert!(verify_sha256(&services, &buffer,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad").is_err());
    // 流式记录消费后必须移除：同一块缓冲区的第二次校验退回整包计算并通过。
    assert!(verify_sha256(&services, &buffer,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad").is_ok());
}

/// 校验下载源仅放行 HTTPS 协议与白名单域名（含官方源、镜像代理与 Node/pnpm 镜像源）。
#[test]
fn download_sources_are_https_and_allowlisted() {
    assert!(validate_download_url("https://nodejs.org/dist/v22/file.zip").is_err());
    assert!(validate_download_url("https://registry.npmjs.org/pnpm/-/pnpm.tgz").is_ok());
    assert!(validate_download_url(
        "https://github.com/git-for-windows/git/releases/download/v2.53.0.windows.2/MinGit-2.53.0.2-64-bit.zip"
    )
    .is_ok());
    assert!(validate_download_url("https://example.com/file.zip").is_err());
    // 国内镜像源（含 npmmirror 302 后的最终落地域名）
    assert!(validate_download_url("https://npmmirror.com/mirrors/node/v22/file.zip").is_ok());
    assert!(
        validate_download_url("https://cdn.npmmirror.com/binaries/node/v22/file.zip").is_ok()
    );
    assert!(validate_download_url("https://registry.npmmirror.com/pnpm/-/pnpm.tgz").is_ok());
    for prefix in crate::config::DSH_MIRROR_PREFIXES {
        assert!(
            validate_download_url(&format!(
                "{prefix}https://github.com/dsh-tauri/deepseek-harness-pkg/releases/latest/download/deepseek-harness-pkg-windows.zip"
            ))
            .is_ok(),
            "镜像前缀应被放行: {prefix}"
        );
    }
}

#[tokio::test]
async fn staged_install_restores_active_core_if_publish_fails() {
    let root = tempfile::tempdir().unwrap();
    let active = root.path().join("dsh");
    let backup = root.path().join(".dsh.backup");
    std::fs::create_dir(&active).unwrap();
    std::fs::write(active.join("entry"), b"working core").unwrap();

    let error = commit_staged_install(&root.path().join("missing"), &active, &backup)
        .await
        .unwrap_err();
    assert!(error.starts_with("INSTALL_COMMIT_FAILED:"), "{error}");
    assert_eq!(
        std::fs::read(active.join("entry")).unwrap(),
        b"working core"
    );
    assert!(!backup.exists());
}

#[tokio::test]
async fn staged_install_replaces_previous_version_and_cleans_backup() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    let root = std::env::temp_dir().join(format!("dsh-atomic-install-{unique}"));
    let dest = root.join("package");
    let staging = root.join("package.installing");
    let backup = root.join("package.backup");
    fs::create_dir_all(&dest).expect("create previous install");
    fs::create_dir_all(&staging).expect("create staged install");
    fs::write(dest.join("version.txt"), "old").expect("write previous version");
    fs::write(staging.join("version.txt"), "new").expect("write staged version");

    commit_staged_install(&staging, &dest, &backup)
        .await
        .expect("commit staged install");

    assert_eq!(fs::read_to_string(dest.join("version.txt")).unwrap(), "new");
    assert!(!staging.exists());
    assert!(!backup.exists());

    // 模拟上次切换在 dest -> backup 后崩溃，本次应先恢复再安全切换。
    fs::rename(&dest, &backup).expect("simulate interrupted switch");
    fs::create_dir_all(&staging).expect("create next staged install");
    fs::write(staging.join("version.txt"), "next").expect("write next version");
    commit_staged_install(&staging, &dest, &backup)
        .await
        .expect("recover and commit");
    assert_eq!(
        fs::read_to_string(dest.join("version.txt")).unwrap(),
        "next"
    );
    assert!(!backup.exists());
    fs::remove_dir_all(root).ok();
}

#[test]
fn staging_directories_are_unique_per_install() {
    let parent = Path::new("deps");
    let first = staging_path(parent, "dsh-0.2.3");
    let second = staging_path(parent, "dsh-0.2.3");

    assert_ne!(first, second);
    let prefix = format!(".dsh-0.2.3.installing-{}-", std::process::id());
    for path in [&first, &second] {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with(&prefix), "{name}");
    }
}

#[tokio::test]
async fn installs_of_the_same_dest_serialize_but_other_dests_do_not() {
    let dest = PathBuf::from("deps").join("dsh-0.2.3");
    let guard = slot_lock(&dest).lock_owned().await;

    assert!(slot_lock(&dest).try_lock_owned().is_err());
    assert!(
        slot_lock(&PathBuf::from("deps").join("dsh-0.2.4"))
            .try_lock_owned()
            .is_ok()
    );

    drop(guard);
    assert!(slot_lock(&dest).try_lock_owned().is_ok());
}

#[tokio::test]
async fn stale_staging_directories_are_swept_before_install() {
    let root = tempfile::tempdir().unwrap();
    let stale = root.path().join(".dsh.installing-1-1");
    let other = root.path().join(".dsh-0.2.3.installing-1-1");
    let installed = root.path().join("dsh");
    for dir in [&stale, &other, &installed] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(stale.join("partial"), b"x").unwrap();

    remove_stale_staging(root.path(), "dsh").await;

    assert!(!stale.exists());
    assert!(other.exists());
    assert!(installed.exists());
}

#[tokio::test]
async fn missing_parent_directory_is_not_an_error_for_staging_sweep() {
    let root = tempfile::tempdir().unwrap();
    remove_stale_staging(&root.path().join("absent"), "dsh").await;
}

#[tokio::test]
async fn interrupted_commit_restores_previous_slot_from_backup_without_network() {
    let root = tempfile::tempdir().unwrap();
    let dest = root.path().join("0.4.0-rc.2");
    let backup = install_backup_path(&dest);
    assert_eq!(
        backup.file_name().unwrap().to_string_lossy(),
        ".0.4.0-rc.2.backup"
    );
    fs::create_dir_all(&backup).unwrap();
    fs::write(backup.join("entry.js"), "old working core").unwrap();

    assert!(recover_interrupted_commit(&dest).await.unwrap());
    assert_eq!(
        fs::read_to_string(dest.join("entry.js")).unwrap(),
        "old working core"
    );
    assert!(!backup.exists());
    assert!(!recover_interrupted_commit(&dest).await.unwrap());
}

#[tokio::test]
async fn interrupted_commit_recovery_waits_for_the_destination_slot_lock() {
    let root = tempfile::tempdir().unwrap();
    let dest = root.path().join("0.4.0-rc.2");
    let backup = install_backup_path(&dest);
    fs::create_dir_all(&backup).unwrap();
    fs::write(backup.join("entry.js"), "old working core").unwrap();
    let guard = slot_lock(&dest).lock_owned().await;

    let mut recovery = Box::pin(recover_interrupted_commit(&dest));
    assert!(
        tokio::time::timeout(Duration::from_millis(80), &mut recovery)
            .await
            .is_err(),
        "recovery must wait for the same destination slot lock as installs"
    );
    assert!(!dest.exists());
    assert!(backup.exists());

    drop(guard);
    assert!(recovery.await.unwrap());
    assert_eq!(
        fs::read_to_string(dest.join("entry.js")).unwrap(),
        "old working core"
    );
}
